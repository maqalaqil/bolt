//! Which services of the cluster want a port on this machine, and what became
//! of it. kubectl reports every change, and the answer goes into the service's
//! status, where every Kubernetes tool looks for it.
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    net::Ipv4Addr,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Protocol {
    Tcp,
    Udp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Port {
    pub number: u16,
    pub protocol: Protocol,
}

/// Opens ports on this machine that lead to a service.
pub(super) trait Ports {
    /// The error tells the user why the port is not available.
    fn open(&mut self, service: Ipv4Addr, port: Port) -> Result<(), String>;
    /// Close all ports of the service.
    fn close(&mut self, service: Ipv4Addr);
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Claim {
    address: Ipv4Addr,
    ports: Vec<Port>,
}

impl Claim {
    /// None if the service wants no port, or another program serves it.
    fn read(service: &Value) -> Option<Self> {
        let spec = &service["spec"];
        let ours = spec["type"] == "LoadBalancer"
            && spec["loadBalancerClass"].is_null()
            && service["metadata"]["deletionTimestamp"].is_null();
        let address = spec["clusterIP"].as_str()?.parse().ok()?;
        let port = |port: &Value| {
            let protocol = match port["protocol"].as_str().unwrap_or("TCP") {
                "TCP" => Protocol::Tcp,
                "UDP" => Protocol::Udp,
                _ => return None,
            };
            let number = port["port"].as_u64()?.try_into().ok()?;
            Some(Port { number, protocol })
        };
        let ports = spec["ports"].as_array()?.iter().filter_map(port);
        ours.then(|| Self {
            address,
            ports: ports.collect(),
        })
    }
}

struct Entry {
    claim: Claim,
    /// Ports that are not open, with the reason.
    failed: Vec<(Port, String)>,
}

impl Entry {
    fn new(claim: Claim, ports: &mut impl Ports) -> Self {
        let wanted = claim.ports.iter();
        let open = |port: &Port| Some((*port, ports.open(claim.address, *port).err()?));
        let failed = wanted.filter_map(open).collect();
        Self { claim, failed }
    }

    /// The part of the status that a load balancer owns.
    fn status(&self) -> Value {
        let failure = |port: &Port| self.failed.iter().find(|(failed, _)| failed == port);
        let ports = self.claim.ports.iter().map(|port| {
            let protocol = match port.protocol {
                Protocol::Tcp => "TCP",
                Protocol::Udp => "UDP",
            };
            let mut entry = json!({"port": port.number, "protocol": protocol});
            if failure(port).is_some() {
                entry["error"] = "PortUnavailable".into();
            }
            entry
        });
        // Without any open port the service stays pending, as it should.
        let open = self.failed.len() < self.claim.ports.len();
        let ingress = match open {
            true => json!([{"hostname": "localhost", "ports": ports.collect::<Vec<_>>()}]),
            false => json!([]),
        };
        json!({"loadBalancer": {"ingress": ingress}})
    }
}

/// `namespace/name` of a service with the status to give it.
pub(super) type Update = (String, Value);

pub(super) struct Services<P> {
    ports: P,
    entries: BTreeMap<String, Entry>,
}

fn key(service: &Value) -> Option<String> {
    let of = |name: &str| service["metadata"][name].as_str();
    Some(format!("{}/{}", of("namespace")?, of("name")?))
}

impl<P: Ports> Services<P> {
    pub fn new(ports: P) -> Self {
        Self {
            ports,
            entries: BTreeMap::new(),
        }
    }

    fn release(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.ports.close(entry.claim.address);
        }
    }

    /// Follow one state of a service.
    fn follow(&mut self, service: &Value) -> Option<Update> {
        let key = key(service)?;
        let Some(claim) = Claim::read(service) else {
            self.release(&key);
            return None;
        };
        if self.entries.get(&key).is_none_or(|old| old.claim != claim) {
            self.release(&key);
            let entry = Entry::new(claim, &mut self.ports);
            self.entries.insert(key.clone(), entry);
        }
        let status = self.entries[&key].status();
        let known = &service["status"]["loadBalancer"]["ingress"];
        let wanted = &status["loadBalancer"]["ingress"];
        let same = known == wanted || (known.is_null() && *wanted == json!([]));
        (!same).then_some((key, status))
    }

    /// One event of a watch.
    pub fn event(&mut self, event: &Value) -> Option<Update> {
        let service = &event["object"];
        match event["type"].as_str() {
            Some("ADDED" | "MODIFIED") => self.follow(service),
            Some("DELETED") => {
                self.release(&key(service)?);
                None
            }
            _ => None,
        }
    }

    /// All services that exist. Others ended while nobody watched.
    pub fn list(&mut self, list: &Value) -> Vec<Update> {
        let services = list["items"].as_array().map_or(&[][..], Vec::as_slice);
        let present: HashSet<_> = services.iter().filter_map(key).collect();
        let gone: Vec<_> = self
            .entries
            .keys()
            .filter(|key| !present.contains(*key))
            .cloned()
            .collect();
        for key in gone {
            self.release(&key);
        }
        services
            .iter()
            .filter_map(|service| self.follow(service))
            .collect()
    }

    /// Try ports again that another program used.
    pub fn retry(&mut self) -> Vec<Update> {
        let mut updates = Vec::new();
        for (key, entry) in &mut self.entries {
            let before = entry.failed.len();
            let address = entry.claim.address;
            entry
                .failed
                .retain(|(port, _)| self.ports.open(address, *port).is_err());
            if entry.failed.len() < before {
                updates.push((key.clone(), entry.status()));
            }
        }
        updates
    }

    /// Ports that could not open, with their service and the reason.
    pub fn problems(&self) -> impl Iterator<Item = (&str, u16, &str)> {
        self.entries.iter().flat_map(|(key, entry)| {
            let failed = entry.failed.iter();
            failed.map(move |(port, reason)| (key.as_str(), port.number, reason.as_str()))
        })
    }
}

#[cfg(test)]
#[path = "services_tests.rs"]
mod tests;

//! Docker built-in discovery and daemon-scoped Linux bridges. The default
//! bridge starts with the first container that uses it.
use super::{
    boolean, error,
    filters::{decode_query_value, values, UniqueMap},
    is_id_prefix, labels, query_args, Container, Http, Reply, State,
};
use crate::network::{Endpoint, NetworkRequest, Project, Subnet};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, rc::Rc};

/// The network of every container that does not choose one.
pub(super) const DEFAULT: &str = "bridge";
const MODES: [&str; 3] = [DEFAULT, "none", "bolt-loopback"];
const MAX_ENDPOINTS: usize = 32;

fn network_id(mode: &str) -> String {
    format!("{:x}", Sha256::digest(format!("bolt:network:{mode}")))
}

pub(super) fn matches_network(mode: &str, key: &str) -> bool {
    mode == key
        || (is_id_prefix(key)
            && ((MODES.contains(&mode) && network_id(mode).starts_with(key))
                || (mode.len() == 64 && mode.starts_with(key))))
}

fn driver(mode: &str) -> &str {
    match mode {
        "none" => "null",
        "bolt-loopback" => mode,
        _ => "bridge",
    }
}

pub(super) type Bridges = BTreeMap<String, Internal>;
pub(super) struct Internal {
    id: String,
    labels: labels::Labels,
    project: Rc<Project>,
    outbound: bool,
    unavailable: bool,
}

pub(super) fn validate_project(name: &str) -> Result<()> {
    ensure!(
        crate::mounts::validate_name(name).is_ok()
            && !is_id_prefix(name)
            && !matches!(
                name,
                "none" | "host" | "bridge" | "default" | "ingress" | "bolt-loopback"
            ),
        "expected a named bridge"
    );
    Ok(())
}

fn empty(value: &Value) -> bool {
    value.is_null()
        || value.as_object().is_some_and(|m| m.is_empty())
        || value.as_array().is_some_and(Vec::is_empty)
}

/// Read the settings of one endpoint. Fields that a client filled in from an
/// earlier inspection are only accepted while they are empty.
pub(super) fn endpoint(network: &str, value: &Value) -> Result<NetworkRequest> {
    let mut request = NetworkRequest {
        network: network.to_owned(),
        ..NetworkRequest::default()
    };
    if value.is_null() {
        return Ok(request);
    }
    for (key, value) in value.as_object().context("expected endpoint settings")? {
        match key.as_str() {
            "Aliases" if !value.is_null() => {
                let list = value.as_array().context("expected DNS aliases")?;
                ensure!(list.len() <= 32, "at most 32 DNS aliases");
                for alias in list {
                    let alias = alias.as_str().context("expected a DNS alias")?;
                    request.aliases.push(alias.to_owned());
                }
            }
            "Aliases" | "IPAMConfig" | "Links" | "DriverOpts" | "DNSNames" if empty(value) => (),
            "NetworkID" | "EndpointID" | "Gateway" | "IPAddress" | "MacAddress" | "IPv6Gateway"
            | "GlobalIPv6Address"
                if value == "" => {}
            "IPPrefixLen" | "GlobalIPv6PrefixLen" | "GwPriority" if value == 0 => (),
            _ => anyhow::bail!("unsupported network endpoint field {key}"),
        }
    }
    ensure!(
        request.aliases.is_empty() || network != DEFAULT,
        "the default bridge has no DNS aliases, create a network for them"
    );
    Ok(request)
}

/// The networks of a new container, the one in HostConfig first.
pub(super) fn endpoints(body: &Value, mode: &str) -> Result<Vec<NetworkRequest>> {
    let mut requests = vec![endpoint(mode, &Value::Null)?];
    let Some(config) = body.get("NetworkingConfig").filter(|c| !empty(c)) else {
        return Ok(requests);
    };
    let config = config.as_object().context("expected NetworkingConfig")?;
    ensure!(
        config.keys().all(|key| key == "EndpointsConfig"),
        "unknown network setting"
    );
    let Some(all) = config.get("EndpointsConfig").filter(|c| !empty(c)) else {
        return Ok(requests);
    };
    for (name, value) in all.as_object().context("expected EndpointsConfig")? {
        let name = if name == "default" { DEFAULT } else { name };
        ensure!(
            bridged(name) && crate::mounts::validate_name(name).is_ok(),
            "{name} cannot be one of several networks"
        );
        if name == mode {
            requests[0] = endpoint(name, value)?;
        } else {
            requests.push(endpoint(name, value)?);
        }
    }
    ensure!(
        requests.len() <= MAX_ENDPOINTS,
        "at most {MAX_ENDPOINTS} networks per container"
    );
    Ok(requests)
}

/// Networks with addresses, as opposed to Docker's and Bolt's special modes.
pub(super) fn bridged(name: &str) -> bool {
    !matches!(name, "none" | "host" | "ingress" | "bolt-loopback") && !name.contains(':')
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
struct Create {
    name: String,
    internal: bool,
    driver: String,
    scope: String,
    labels: Option<UniqueMap<String>>,
    ingress: bool,
    attachable: bool,
    config_only: bool,
    config_from: Value,
    options: Value,
    #[serde(rename = "IPAM")]
    ipam: Value,
    #[serde(rename = "EnableIPv6")]
    ipv6: Option<bool>,
    #[serde(rename = "EnableIPv4")]
    ipv4: Option<bool>,
    #[serde(rename = "CheckDuplicate")]
    _duplicate: Option<bool>,
}

impl Create {
    fn parse(body: &[u8]) -> Result<Self> {
        ensure!(
            body.trim_ascii_start().starts_with(b"{"),
            "expected network options object"
        );
        let request: Self = serde_json::from_slice(body)?;
        validate_project(&request.name)?;
        ensure!(
            matches!(request.driver.as_str(), "" | "bridge")
                && matches!(request.scope.as_str(), "" | "local")
                && !request.ingress
                && !request.attachable
                && !request.config_only
                && request.ipv6 != Some(true)
                && request.ipv4 != Some(false)
                && empty(&request.options)
                && empty(&request.config_from),
            "only local IPv4 bridges with default options are supported"
        );
        if !request.ipam.is_null() {
            for (key, value) in request.ipam.as_object().context("expected IPAM object")? {
                ensure!(
                    match key.as_str() {
                        "Driver" => value == "" || value == "default",
                        "Config" | "Options" => empty(value),
                        _ => false,
                    },
                    "custom IPAM is unsupported"
                );
            }
        }
        Ok(request)
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Filters {
    #[serde(deserialize_with = "values")]
    name: Vec<String>,
    #[serde(deserialize_with = "values")]
    id: Vec<String>,
    #[serde(deserialize_with = "values")]
    driver: Vec<String>,
    #[serde(deserialize_with = "values")]
    scope: Vec<String>,
    #[serde(rename = "type", deserialize_with = "values")]
    kind: Vec<String>,
    label: labels::Filter,
}

fn literal(pattern: &str) -> &str {
    let name = pattern.strip_prefix('^').unwrap_or(pattern);
    name.strip_suffix('$').unwrap_or(name)
}

impl Filters {
    fn parse(query: &str) -> Result<Self> {
        let mut args = query_args(query)?;
        let filters: Self = if let Some(encoded) = args.remove("filters") {
            let raw = decode_query_value(encoded)?;
            ensure!(
                raw.trim_start().starts_with('{'),
                "expected network filters object"
            );
            serde_json::from_str(&raw)?
        } else {
            Self::default()
        };
        ensure!(args.is_empty(), "unsupported network list option");
        for pattern in &filters.name {
            ensure!(
                crate::mounts::validate_name(literal(pattern)).is_ok(),
                "expected a network name with optional anchors"
            );
        }
        for id in &filters.id {
            ensure!(
                (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid network ID filter"
            );
        }
        for value in filters.driver.iter().chain(&filters.scope) {
            ensure!(
                crate::mounts::validate_name(value).is_ok(),
                "invalid network driver or scope"
            );
        }
        for kind in &filters.kind {
            ensure!(
                matches!(kind.as_str(), "builtin" | "custom"),
                "invalid network type"
            );
        }
        Ok(filters)
    }

    fn matches(&self, mode: &str, bridge: Option<&Internal>) -> bool {
        let id = bridge
            .map(|b| b.id.clone())
            .unwrap_or_else(|| network_id(mode));
        let accepts =
            |values: &[String], name: &str| values.is_empty() || values.iter().any(|s| s == name);
        let builtin = MODES.contains(&mode);
        bridge.map_or_else(
            || self.label.is_empty(),
            |b| self.label.matches(b.labels.map()),
        ) && accepts(&self.kind, if builtin { "builtin" } else { "custom" })
            && accepts(&self.scope, "local")
            && accepts(&self.driver, driver(mode))
            && (self.id.is_empty()
                || self
                    .id
                    .iter()
                    .any(|s| id.starts_with(&s.to_ascii_lowercase())))
            && (self.name.is_empty()
                || self.name.iter().any(|s| {
                    let part = literal(s);
                    match (s.starts_with('^'), s.ends_with('$')) {
                        (true, true) => mode == part,
                        (true, false) => mode.starts_with(part),
                        (false, true) => mode.ends_with(part),
                        _ => mode.contains(part),
                    }
                }))
    }
}

impl Container {
    fn endpoint(&self, id: &str) -> Option<String> {
        (self.child.is_some() && self.exit.get().is_none())
            .then(|| format!("{:x}", Sha256::digest(format!("bolt:endpoint:{id}"))))
    }

    pub(super) fn network_settings(&self, id: &str) -> Value {
        let running = self.endpoint(id);
        let endpoints = self.job.network.networks();
        if self.job.network.api_network().is_none() {
            let mode = self.network_mode();
            let data = json!({
                "NetworkID": network_id(mode), "EndpointID": running.unwrap_or_default(),
                "IPAddress": "", "Gateway": "", "MacAddress": ""
            });
            return json!({(mode): data});
        }
        let rows = endpoints.iter().map(|endpoint| {
            let mut data = json!({
                "NetworkID": endpoint.id().unwrap_or_default(), "EndpointID": "",
                "IPAddress": "", "Gateway": "", "MacAddress": "", "Aliases": endpoint.names()
            });
            if let Some((ip, subnet)) = endpoint.address().filter(|_| running.is_some()) {
                data["EndpointID"] = json!(endpoint_id(id, endpoint));
                data["IPAddress"] = json!(ip);
                data["IPPrefixLen"] = json!(subnet.prefix);
                data["MacAddress"] = json!(mac(ip));
                data["DNSNames"] = json!(endpoint.names());
                if endpoint.outbound() {
                    data["Gateway"] = json!(subnet.gateway);
                }
            }
            (endpoint.network().to_owned(), data)
        });
        Value::Object(rows.collect())
    }
}

fn endpoint_id(container: &str, endpoint: &Endpoint) -> String {
    let network = endpoint.id().unwrap_or_default();
    format!(
        "{:x}",
        Sha256::digest(format!("bolt:endpoint:{container}:{network}"))
    )
}

fn mac(ip: std::net::Ipv4Addr) -> String {
    let bytes = crate::network::mac(ip).map(|b| format!("{b:02x}"));
    bytes.join(":")
}

/// Follow a container's new name. The default bridge resolves no names.
pub(super) fn rename(mode: &mut crate::network::Mode, name: &str) -> Result<()> {
    // Only the new name can be invalid, so the first network finds out.
    let mut named = mode.networks_mut().iter_mut();
    named.try_for_each(|endpoint| match endpoint.network() {
        DEFAULT => Ok(()),
        _ => endpoint.rename(name),
    })
}

impl State {
    // The daemon never mutates the bridge map between building this part
    // of the poll set and consuming it, so the iteration order is stable.
    pub(super) fn watch_bridges(&self, fds: &mut Vec<libc::pollfd>) {
        for network in self.bridges.values() {
            let fd = if network.unavailable {
                -1
            } else {
                network.project.descriptor()
            };
            fds.push(super::pollfd(fd, libc::POLLIN));
        }
    }

    pub(super) fn check_bridges(&mut self, events: &[libc::pollfd]) -> Result<()> {
        for ((name, bridge), event) in self.bridges.iter_mut().zip(events) {
            if bridge.unavailable || !bridge.project.lost(event.revents != 0) {
                continue;
            }
            bridge.unavailable = true;
            eprintln!("bolt: bridge {name} failed, stopping its containers");
            for c in self.jobs.values_mut() {
                let networks = c.job.network.networks();
                if networks.iter().any(|e| e.network() == name)
                    && c.child.is_some()
                    && c.exit.get().is_none()
                    && c.reap(false)?.is_none()
                {
                    c.ready = false;
                    c.reap(true)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn create_network(&mut self, body: &[u8], query: &str) -> Result<Reply> {
        ensure!(query.is_empty(), "unsupported network creation option");
        let request = Create::parse(body)?;
        if self.bridges.contains_key(&request.name) {
            return Ok(error(409, "a network with this name already exists"));
        }
        if self.bridges.keys().filter(|name| *name != DEFAULT).count() >= 16 {
            return Ok(error(409, "at most 16 networks per daemon"));
        }
        let labels = labels::Labels::from_map(request.labels)?;
        let id = self.new_id(std::time::SystemTime::now());
        if let Err(e) = self.open_network(&id, request.name, labels, !request.internal) {
            eprintln!("bolt: creating internal bridge: {e:#}");
            return Ok(error(500, "could not create internal bridge, check user namespaces, iproute2 and bridge support"));
        }
        if let Err(e) = self.records.add_network(&id, body) {
            eprintln!("bolt: saving internal bridge: {e:#}");
            self.bridges.retain(|_, network| network.id != id);
            return Ok(error(500, "could not save the network, check the store"));
        }
        Ok(Http(201, json!({"Id":id,"Warning":""})))
    }

    /// Start a network again after another server has created it.
    pub(super) fn restore_network(&mut self, id: &str, request: &[u8]) -> Result<()> {
        let request = Create::parse(request)?;
        let labels = labels::Labels::from_map(request.labels)?;
        self.open_network(id, request.name, labels, !request.internal)
    }

    fn open_network(
        &mut self,
        id: &str,
        name: String,
        labels: labels::Labels,
        outbound: bool,
    ) -> Result<()> {
        let network = Internal {
            id: id.to_owned(),
            labels,
            project: self.start_project(outbound)?,
            outbound,
            unavailable: false,
        };
        self.bridges.insert(name, network);
        Ok(())
    }

    fn bridge_lookup(&self, key: &str) -> Result<Option<(&str, &Internal)>> {
        let mut found = self.bridges.iter().filter(|(name, bridge)| {
            key == name.as_str() || (is_id_prefix(key) && bridge.id.starts_with(key))
        });
        let first = found.next();
        ensure!(found.next().is_none(), "ambiguous network ID");
        Ok(first.map(|(name, network)| (name.as_str(), network)))
    }

    fn start_project(&self, outbound: bool) -> Result<Rc<Project>> {
        let running = self.bridges.values().filter(|b| !b.unavailable);
        let subnet = crate::network::free_subnet(running.map(|b| b.project.subnet()))?;
        Project::start(subnet, outbound)
    }

    /// Start the default bridge, or replace it after its helper was lost.
    fn default_bridge(&mut self) -> Result<()> {
        if self.bridges.get(DEFAULT).is_some_and(|b| !b.unavailable) {
            return Ok(());
        }
        let project = self
            .start_project(true)
            .inspect_err(|e| eprintln!("bolt: starting the default bridge: {e:#}"))
            .context("could not start the default bridge (choose --network none to run offline)")?;
        self.bridges.insert(
            DEFAULT.to_owned(),
            Internal {
                id: network_id(DEFAULT),
                labels: labels::Labels::default(),
                project,
                outbound: true,
                unavailable: false,
            },
        );
        Ok(())
    }

    /// The full name of a network with addresses, or of a built-in mode.
    pub(super) fn network_name(&self, key: &str) -> Result<Option<String>> {
        if let Some(mode) = MODES.into_iter().find(|mode| matches_network(mode, key)) {
            return Ok(Some(mode.to_owned()));
        }
        let found = self.bridge_lookup(key)?;
        Ok(found.map(|(name, _)| name.to_owned()))
    }

    /// Reserve an address in the requested network. As in Docker, only named
    /// networks resolve container names.
    pub(super) fn assign_endpoint(
        &mut self,
        endpoint: &mut Endpoint,
        container: Option<&str>,
    ) -> Result<()> {
        if matches_network(DEFAULT, endpoint.network()) {
            self.default_bridge()?;
        }
        let key = endpoint.network().to_owned();
        let found = self.bridge_lookup(&key)?;
        let (name, bridge) = found.with_context(|| format!("network {key} not found"))?;
        let container = container.filter(|_| name != DEFAULT);
        endpoint.assign(name, &bridge.id, &bridge.project, container)
    }

    pub(super) fn configure_network(
        &mut self,
        mode: &mut crate::network::Mode,
        container: Option<&str>,
    ) -> Result<()> {
        if mode.api_network().is_none() {
            return Ok(());
        }
        for endpoint in mode.networks_mut() {
            self.assign_endpoint(endpoint, container)?;
        }
        let mut names: Vec<&str> = mode.networks().iter().map(Endpoint::network).collect();
        names.sort_unstable();
        ensure!(
            names.windows(2).all(|pair| pair[0] != pair[1]),
            "a container can join a network only once"
        );
        mode.settle_networks();
        Ok(())
    }

    pub(super) fn remove_network(&mut self, key: &str, query: &str) -> Result<Reply> {
        ensure!(query.is_empty(), "unsupported network removal option");
        crate::mounts::validate_name(key)?;
        if MODES.iter().any(|mode| matches_network(mode, key)) {
            return Ok(error(403, "built-in networks cannot be removed"));
        }
        let Some((name, _)) = self.bridge_lookup(key)? else {
            return Ok(error(404, "network not found"));
        };
        let uses = |c: &Container| c.job.network.networks().iter().any(|e| e.network() == name);
        if self.jobs.values().any(uses) {
            return Ok(error(409, "remove containers using this network first"));
        }
        let name = name.to_owned();
        if let Some(network) = self.bridges.remove(&name) {
            self.records.remove_network(&network.id);
        }
        Ok(Http(204, Value::Null))
    }

    fn network_record(&self, mode: &str) -> Value {
        let mut endpoints = serde_json::Map::new();
        for (id, c) in &self.jobs {
            let endpoint = c.job.network.networks().iter();
            let endpoint = endpoint.clone().find(|e| e.network() == mode);
            if endpoint.is_none() && c.network_mode() != mode {
                continue;
            }
            let Some(fallback) = c.endpoint(id) else {
                continue;
            };
            let identity = endpoint.map_or(fallback, |e| endpoint_id(id, e));
            let (mac, address) = endpoint
                .and_then(Endpoint::address)
                .map(|(ip, subnet)| (mac(ip), format!("{ip}/{}", subnet.prefix)))
                .unwrap_or_default();
            endpoints.insert(
                id.clone(),
                json!({
                    "Name": c.name(id).trim_start_matches('/'), "EndpointID": identity,
                    "MacAddress": mac, "IPv4Address": address, "IPv6Address": ""
                }),
            );
        }
        let mut record = json!({
            "Name": mode, "Id": network_id(mode), "Driver": driver(mode),
            "Scope": "local", "Internal": mode != DEFAULT, "Attachable": false,
            "Ingress": false, "EnableIPv6": false, "IPAM": {"Driver":"null","Config":[]},
            "Containers": endpoints, "Options": {}, "Labels": {}
        });
        if driver(mode) == DEFAULT {
            record["IPAM"] = json!({"Driver":"default","Config":[]});
        }
        if let Some(bridge) = self.bridges.get(mode) {
            record["Id"] = json!(bridge.id);
            record["Labels"] = json!(bridge.labels.map());
            record["Internal"] = json!(!bridge.outbound);
            let subnet: Subnet = bridge.project.subnet();
            let mut config = json!({"Subnet": subnet.to_string()});
            if bridge.outbound {
                config["Gateway"] = json!(subnet.gateway);
            }
            record["IPAM"]["Config"] = json!([config]);
        }
        record
    }

    pub(super) fn network_list(&self, query: &str) -> Result<Reply> {
        let filters = Filters::parse(query)?;
        let rows = MODES
            .into_iter()
            .chain(
                self.bridges
                    .keys()
                    .map(String::as_str)
                    .filter(|name| *name != DEFAULT),
            )
            .filter(|mode| filters.matches(mode, self.bridges.get(*mode)))
            .map(|mode| self.network_record(mode))
            .collect();
        Ok(Http(200, Value::Array(rows)))
    }

    pub(super) fn network_inspect(&self, key: &str, query: &str) -> Result<Reply> {
        let mut args = query_args(query)?;
        boolean(args.remove("verbose"))?;
        let scope = args.remove("scope").unwrap_or("local");
        ensure!(args.is_empty(), "unsupported network inspect option");
        ensure!(
            crate::mounts::validate_name(key).is_ok(),
            "invalid network name or ID"
        );
        ensure!(
            matches!(scope, "local" | "global" | "swarm"),
            "invalid network scope"
        );
        if scope == "local" {
            if let Some(mode) = MODES.into_iter().find(|mode| matches_network(mode, key)) {
                return Ok(Http(200, self.network_record(mode)));
            }
            if let Some((name, _)) = self.bridge_lookup(key)? {
                return Ok(Http(200, self.network_record(name)));
            }
        }
        Ok(error(404, "network not found"))
    }
}

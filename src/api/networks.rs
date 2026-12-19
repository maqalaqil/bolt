//! Docker built-in discovery and daemon-scoped Linux bridges. The default
//! bridge starts with the first container that uses it.
use super::{
    boolean,
    bridges::{self, Create, Options},
    error,
    filters::{decode_query_value, values},
    is_id_prefix, labels, query_args,
    saving::{Later, Step},
    Container, Http, Pending, Reply, State,
};
use crate::network::{
    self, Addresses, Endpoint, Lender, NetworkRequest, Plan, Project, Refused, Share,
};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, rc::Rc};

/// The network of every container that does not choose one.
pub(super) const DEFAULT: &str = "bridge";
const MODES: [&str; 4] = [DEFAULT, "host", "none", "bolt-loopback"];
const MAX_ENDPOINTS: usize = 32;

/// Each removal uses the same store acknowledgement and rollback as DELETE.
pub(super) fn prune_result(items: &[(String, Later)]) -> Reply {
    if !items
        .iter()
        .all(|(_, reply)| matches!(*reply.borrow(), Some(Http(204, _))))
    {
        return error(500, "network prune incomplete, check remaining networks");
    }
    let deleted: Vec<_> = items.iter().map(|(name, _)| name).collect();
    Http(200, json!({"NetworksDeleted":deleted}))
}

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
        "host" | "bolt-loopback" => mode,
        _ => "bridge",
    }
}

pub(super) type Bridges = BTreeMap<String, Internal>;
pub(super) struct Internal {
    pub(super) id: String,
    labels: labels::Labels,
    project: Rc<Project>,
    options: Options,
    internal: bool,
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

pub(super) fn empty(value: &Value) -> bool {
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
            "IPAMConfig" if !empty(value) => {
                for (key, value) in value.as_object().context("expected IPAMConfig")? {
                    match key.as_str() {
                        "IPv4Address" if value == "" => (),
                        "IPv4Address" => {
                            let ip = value.as_str().and_then(|ip| ip.parse().ok());
                            request.address = Some(ip.context("invalid IPv4 address")?);
                        }
                        _ if empty(value) || value == "" => (),
                        _ => anyhow::bail!("unsupported endpoint address option {key}"),
                    }
                }
            }
            "MacAddress" if value != "" => {
                request.mac = Some(hardware(value.as_str().unwrap_or_default())?);
            }
            "GwPriority" => {
                let priority = value.as_i64();
                request.priority = priority.context("GwPriority must be a number")?;
            }
            "Links" if !empty(value) => {
                for link in value.as_array().context("expected links")? {
                    request.links.push(link_request(link)?);
                }
            }
            "Aliases" | "IPAMConfig" | "Links" | "DriverOpts" | "DNSNames" if empty(value) => (),
            "NetworkID" | "EndpointID" | "Gateway" | "IPAddress" | "MacAddress" | "IPv6Gateway"
            | "GlobalIPv6Address"
                if value == "" => {}
            // Testcontainers for Go repeats the ID of the network that it
            // names. State::check_network_ids compares the two.
            "NetworkID" if value.as_str().is_some_and(is_id_prefix) => (),
            "IPPrefixLen" | "GlobalIPv6PrefixLen" if value == 0 => (),
            _ => anyhow::bail!("unsupported network endpoint field {key}"),
        }
    }
    ensure!(
        request.aliases.is_empty() || network != DEFAULT,
        "the default bridge has no DNS aliases, create a network for them"
    );
    Ok(request)
}

/// `db:store` gives the container db the extra name store.
pub(super) fn link_request(value: &Value) -> Result<(String, String)> {
    let text = value.as_str().context("expected a link")?;
    let (name, alias) = text.split_once(':').unwrap_or((text, text));
    let (name, alias) = (name.trim_start_matches('/'), alias.trim_start_matches('/'));
    // Inspected links look like /db:/web/store.
    let alias = alias.rsplit('/').next().unwrap_or(alias);
    ensure!(
        crate::mounts::validate_name(name).is_ok(),
        "invalid link {text:?}"
    );
    Ok((name.to_owned(), network::dns_name(alias)?))
}

pub(super) fn hardware(text: &str) -> Result<[u8; 6]> {
    let parts: Vec<&str> = text.split([':', '-']).collect();
    let byte = |part: &&str| {
        u8::from_str_radix(part, 16)
            .ok()
            .filter(|_| part.len() == 2)
    };
    let bytes: Option<Vec<u8>> = parts.iter().map(byte).collect();
    let bytes: Option<[u8; 6]> = bytes.and_then(|bytes| bytes.try_into().ok());
    let bytes = bytes.with_context(|| format!("invalid MAC address {text:?}"))?;
    ensure!(
        bytes[0] & 1 == 0 && bytes != [0; 6],
        "MAC address {text} does not belong to one device"
    );
    Ok(bytes)
}

/// The network IDs that a client repeated in its endpoints, by network.
pub(super) fn repeated_ids(body: &Value) -> Vec<(String, String)> {
    let all = body["NetworkingConfig"]["EndpointsConfig"].as_object();
    all.into_iter()
        .flatten()
        .filter_map(|(name, value)| {
            let id = value["NetworkID"].as_str().filter(|id| !id.is_empty())?;
            let name = if name == "default" { DEFAULT } else { name };
            Some((name.to_owned(), id.to_owned()))
        })
        .collect()
}

/// The networks of a new container, the one in HostConfig first.
pub(super) fn endpoints(body: &Value, mode: &str) -> Result<Vec<NetworkRequest>> {
    let mut requests = listed_endpoints(body, mode)?;
    let main = &mut requests[0];
    // Older clients set these outside of the endpoint.
    match &body["MacAddress"] {
        Value::Null => (),
        Value::String(text) if text.is_empty() => (),
        value => {
            let mac = hardware(value.as_str().context("MacAddress must be a string")?)?;
            ensure!(
                main.mac.is_none_or(|own| own == mac),
                "conflicting MAC addresses"
            );
            main.mac = Some(mac);
        }
    }
    let links = &body["HostConfig"]["Links"];
    if !empty(links) {
        for link in links.as_array().context("expected links")? {
            let link = link_request(link)?;
            if !main.links.contains(&link) {
                main.links.push(link);
            }
        }
    }
    Ok(requests)
}

fn listed_endpoints(body: &Value, mode: &str) -> Result<Vec<NetworkRequest>> {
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
            if mode.starts_with("container:") {
                return json!({});
            }
            let data = json!({
                "NetworkID": network_id(mode), "EndpointID": running.unwrap_or_default(),
                "IPAddress": "", "Gateway": "", "MacAddress": ""
            });
            return json!({(mode): data});
        }
        let rows = endpoints.iter().map(|endpoint| {
            let request = endpoint.request();
            let mut data = json!({
                "NetworkID": endpoint.id().unwrap_or_default(), "EndpointID": "",
                "IPAddress": "", "Gateway": "", "MacAddress": "", "Aliases": endpoint.names(),
                "GwPriority": request.priority
            });
            if let Some(ip) = request.address {
                data["IPAMConfig"] = json!({"IPv4Address": ip});
            }
            if let Some(mac) = request.mac {
                data["MacAddress"] = json!(mac_text(mac));
            }
            if !request.links.is_empty() {
                data["Links"] = json!(link_list(&request.links));
            }
            if let Some((ip, subnet)) = endpoint.address().filter(|_| running.is_some()) {
                data["EndpointID"] = json!(endpoint_id(id, endpoint));
                data["IPAddress"] = json!(ip);
                data["IPPrefixLen"] = json!(subnet.prefix);
                data["MacAddress"] = json!(endpoint.mac().map(mac_text));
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

pub(super) fn mac_text(mac: [u8; 6]) -> String {
    mac.map(|b| format!("{b:02x}")).join(":")
}

fn link_list(links: &[(String, String)]) -> Vec<String> {
    let text = |(name, alias): &(String, String)| format!("{name}:{alias}");
    links.iter().map(text).collect()
}

/// Follow a container's new name. The default bridge resolves no names.
pub(super) fn rename(mode: &mut crate::network::Mode, name: Option<&str>) -> Result<()> {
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
        let mut request = Create::parse(body)?;
        let (labels, options) = (request.labels()?, request.options()?);
        let addresses = request.addresses()?;
        if self.bridges.contains_key(&request.name) || self.network_name_reserved(&request.name) {
            return Ok(error(409, "a network with this name already exists"));
        }
        if self.bridges.keys().filter(|name| *name != DEFAULT).count() >= 16 {
            return Ok(error(409, "at most 16 networks per daemon"));
        }
        let internal = request.internal;
        let overlaps = |chosen: &Addresses| {
            let mut used = self.bridges.values().filter(|b| !b.unavailable);
            used.any(|b| {
                let other = b.project.plan().addresses.subnet;
                other.overlaps(chosen.subnet)
            })
        };
        if addresses.as_ref().is_some_and(overlaps) {
            return Ok(error(
                403,
                "invalid pool request: Pool overlaps with other one on this address space",
            ));
        }
        let project = match self.start_project(addresses, |a| options.plan(a, internal)) {
            Ok(project) => project,
            Err(e) => {
                eprintln!("bolt: creating network: {e:#}");
                return Ok(error(
                    500,
                    "could not create the network, check the daemon log, user namespaces and kernel bridge support",
                ));
            }
        };
        let id = self.new_id(std::time::SystemTime::now());
        // The record names the subnet, so that a restored network keeps the
        // addresses of its containers.
        let stored = stored_request(body, &project.plan().addresses)?;
        let network = Internal {
            id: id.clone(),
            labels,
            project,
            options,
            internal,
            unavailable: false,
        };
        let ticket = self.records.add_network(&id, &stored)?;
        Ok(self.after_saving(ticket, Step::AddNetwork(request.name, network)))
    }

    /// Start a network again after another server has created it.
    pub(super) fn restore_network(&mut self, id: &str, request: &[u8]) -> Result<()> {
        let mut request = Create::parse(request)?;
        let (labels, options) = (request.labels()?, request.options()?);
        let addresses = request.addresses()?;
        let internal = request.internal;
        let project = self.start_project(addresses, |a| options.plan(a, internal))?;
        let network = Internal {
            id: id.to_owned(),
            labels,
            project,
            options,
            internal,
            unavailable: false,
        };
        self.bridges.insert(request.name, network);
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

    fn start_project(
        &self,
        addresses: Option<Addresses>,
        plan: impl FnOnce(Addresses) -> Plan,
    ) -> Result<Rc<Project>> {
        let automatic = || -> Result<Addresses> {
            let running = self.bridges.values().filter(|b| !b.unavailable);
            let used = running.map(|b| b.project.plan().addresses.subnet);
            Ok(Addresses::automatic(network::free_subnet(used)?))
        };
        let addresses = addresses.map_or_else(automatic, Ok)?;
        Project::start(plan(addresses))
    }

    /// Start the default bridge, or replace it after its helper was lost.
    fn default_bridge(&mut self) -> Result<()> {
        if self.bridges.get(DEFAULT).is_some_and(|b| !b.unavailable) {
            return Ok(());
        }
        let project = self
            .start_project(None, |addresses| Plan::new(addresses, true))
            .inspect_err(|e| eprintln!("bolt: starting the default bridge: {e:#}"))
            .context("could not start the default bridge (choose --network none to run offline)")?;
        self.bridges.insert(
            DEFAULT.to_owned(),
            Internal {
                id: network_id(DEFAULT),
                labels: labels::Labels::default(),
                project,
                options: Options::default(),
                internal: false,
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
        ensure!(
            name != DEFAULT || endpoint.request().address.is_none(),
            "user specified IP address is supported on user defined networks only"
        );
        let container = container.filter(|_| name != DEFAULT);
        endpoint.assign(name, &bridge.id, &bridge.project, container)
    }

    /// Find the addresses of linked containers. They can change between starts.
    pub(super) fn resolve_links(&mut self, id: &str) -> Result<()> {
        let Some(c) = self.jobs.get(id) else {
            return Ok(());
        };
        let mut found = Vec::new();
        for endpoint in c.job.network.networks() {
            let mut linked = Vec::new();
            for (name, alias) in &endpoint.request().links {
                let other = self.jobs.get(self.expand_id(name, false).as_ref());
                let missing = || network::Refused(format!("could not get container for {name}"));
                let other = other.with_context(missing)?;
                let running = other.child.is_some() && other.exit.get().is_none();
                ensure!(
                    endpoint.network() != DEFAULT || running,
                    network::Refused(format!("Cannot link to a non running container: {name}"))
                );
                let same = |e: &&Endpoint| e.network() == endpoint.network();
                let peer = other.job.network.networks().iter().find(same);
                let address = peer.and_then(Endpoint::address);
                let (ip, _) = address.with_context(|| {
                    network::Refused(format!(
                        "Cannot link to {name}, as it does not belong to network {}",
                        endpoint.network()
                    ))
                })?;
                let mut names = vec![alias.clone()];
                names.extend(network::dns_name(name).ok().filter(|n| n != alias));
                linked.push((ip, names));
            }
            found.push(linked);
        }
        if let Some(c) = self.jobs.get_mut(id) {
            for (endpoint, linked) in c.job.network.networks_mut().iter_mut().zip(found) {
                endpoint.link(linked);
            }
        }
        Ok(())
    }

    /// Name the other container by its ID, which never changes hands. A chain
    /// that ends at the host leads there directly.
    pub(super) fn resolve_share(&self, job: &mut crate::runtime::Job) -> Result<()> {
        let Some(Share::Container(name)) = job.network.shared() else {
            return Ok(());
        };
        let id = self.expand_id(name, true).into_owned();
        let other = self.jobs.get(&id);
        let other = other.with_context(|| format!("No such container: {name}"))?;
        let dns = job.network.dns();
        ensure!(
            dns.hosts.is_empty(),
            "conflicting options: custom host-to-IP mapping and the network mode"
        );
        ensure!(
            dns.servers.is_empty() && dns.search.is_empty() && dns.options.is_empty(),
            "conflicting options: dns and the network mode"
        );
        job.hostname.clone_from(&other.job.hostname);
        let share = match other.job.network.shared() {
            Some(Share::Host) => Share::Host,
            _ => Share::Container(format!("container:{id}")),
        };
        job.network.share_again(share);
        Ok(())
    }

    /// Find the running container whose network this one shares.
    pub(super) fn lender(&self, id: &str) -> Result<Option<Lender>> {
        let shared = self.jobs.get(id).and_then(|c| c.job.network.shared());
        let Some(Share::Container(mode)) = shared else {
            return Ok(None);
        };
        let other = self.jobs.get(mode.trim_start_matches("container:"));
        let running = other.filter(|c| c.child.is_some() && c.exit.get().is_none());
        let pidfd = running.and_then(|c| Some((c, c.pidfd.as_ref()?)));
        let (other, pidfd) = pidfd.with_context(|| {
            Refused(format!(
                "cannot join network namespace of a non running container: {mode}"
            ))
        })?;
        Lender::new(pidfd, &other.job.network, &other.job.hostname).map(Some)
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

    /// A network ID in an endpoint must belong to the network it is listed under.
    pub(super) fn check_network_ids(&self, ids: &[(String, String)]) -> Result<()> {
        for (key, id) in ids {
            let found = self.bridge_lookup(key)?.map(|(_, bridge)| &bridge.id);
            ensure!(
                found.is_some_and(|found| found.starts_with(id.as_str())),
                "NetworkID does not name network {key}"
            );
        }
        Ok(())
    }

    fn network_in_use(&self, name: &str) -> bool {
        self.jobs
            .values()
            .any(|c| c.job.network.networks().iter().any(|e| e.network() == name))
    }

    pub(super) fn prune_networks(&mut self, query: &str) -> Result<Reply> {
        let filters = super::prune::Filters::for_networks(query)?;
        let names: Vec<_> = self
            .bridges
            .iter()
            .filter(|(name, bridge)| {
                !MODES.contains(&name.as_str())
                    && filters.accepts(bridge.labels.map())
                    && !self.network_in_use(name)
            })
            .map(|(name, _)| name.clone())
            .collect();
        let mut items = Vec::with_capacity(names.len());
        for name in names {
            let reply = match self.remove_network(&name, "")? {
                Reply::Wait(Pending::Saved(answer)) => answer,
                immediate => Later::new(std::cell::RefCell::new(Some(immediate))),
            };
            items.push((name, reply));
        }
        if items.iter().all(|(_, reply)| reply.borrow().is_some()) {
            return Ok(prune_result(&items));
        }
        Ok(Reply::Wait(Pending::PrunedNetworks(items)))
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
        if self.network_in_use(name) {
            return Ok(error(409, "remove containers using this network first"));
        }
        let name = name.to_owned();
        let Some(network) = self.bridges.remove(&name) else {
            return Ok(error(404, "network not found"));
        };
        let ticket = self.records.remove_network(&network.id);
        Ok(self.after_saving(ticket, Step::RemoveNetwork(name, network)))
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
                .and_then(|e| e.address().zip(e.mac()))
                .map(|((ip, subnet), mac)| (mac_text(mac), format!("{ip}/{}", subnet.prefix)))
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
            "Scope": "local", "Internal": !matches!(mode, DEFAULT | "host"), "Attachable": false,
            "Ingress": false, "EnableIPv6": false, "IPAM": {"Driver":"null","Config":[]},
            "Containers": endpoints, "Options": {}, "Labels": {}
        });
        if driver(mode) == DEFAULT {
            record["IPAM"] = json!({"Driver":"default","Config":[]});
        }
        if let Some(bridge) = self.bridges.get(mode) {
            record["Id"] = json!(bridge.id);
            record["Labels"] = json!(bridge.labels.map());
            record["Internal"] = json!(bridge.internal);
            record["Options"] = json!(bridge.options.given);
            let plan = bridge.project.plan();
            record["IPAM"]["Config"] = bridges::inspect(&plan.addresses, plan.outbound);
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

/// The creation request of a network as its record keeps it: with the subnet
/// that the server chose.
fn stored_request(body: &[u8], addresses: &Addresses) -> Result<Vec<u8>> {
    let mut request: serde_json::Value = serde_json::from_slice(body)?;
    request["IPAM"] = json!({ "Config": bridges::inspect(addresses, true) });
    Ok(serde_json::to_vec(&request)?)
}

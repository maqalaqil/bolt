//! Translate one service into the engine's request to create a container.
//! Every field is taken out of the service. Whatever remains at the end is a
//! setting that Compose would otherwise ignore, so it becomes an error.
use super::{dotenv::Variables, schema::scalar, units};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value as Json};
use std::collections::BTreeMap;
use yaml_serde::{Mapping, Value};

pub(super) struct Names<'a> {
    pub project: &'a str,
    /// Engine names of networks and volumes by their key in the project.
    pub networks: &'a BTreeMap<String, String>,
    pub volumes: &'a BTreeMap<String, String>,
    /// Files that secrets and configs refer to, by section and key.
    pub files: &'a BTreeMap<(&'static str, String), Stored>,
}

/// Where the content of a secret or config comes from.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Stored {
    File(String),
    Content(String),
}

/// A file that Compose writes into the container before it starts.
#[derive(Debug, PartialEq)]
pub(super) struct Upload {
    pub target: String,
    pub content: String,
    pub mode: u32,
    pub uid: u64,
    pub gid: u64,
}

#[derive(Debug, Default)]
pub(super) struct Request {
    pub body: Json,
    pub platform: Option<String>,
    pub uploads: Vec<Upload>,
    /// Services whose containers this one refers to, by body field.
    pub peers: Vec<(Peer, String)>,
    pub warnings: Vec<String>,
    /// The policy of a `deploy` section. `restart` wins over it.
    restart: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Peer {
    Network,
    Ipc,
    Pid,
    /// The mode of the mount, such as `ro`.
    Volumes,
}

struct Fields(Mapping);

impl Fields {
    fn take(&mut self, key: &str) -> Option<Value> {
        self.0.remove(key).filter(|value| !value.is_null())
    }

    fn text(&mut self, key: &str) -> Option<String> {
        self.take(key).as_ref().and_then(scalar)
    }

    fn flag(&mut self, key: &str) -> Option<bool> {
        self.take(key)?.as_bool()
    }

    fn int(&mut self, key: &str) -> Result<Option<i64>> {
        self.text(key)
            .map(|text| text.parse().with_context(|| format!("invalid {key}")))
            .transpose()
    }

    /// Permission bits: octal with a leading zero, as YAML writes them.
    fn mode(&mut self, key: &str) -> Result<Option<u32>> {
        let Some(text) = self.text(key) else {
            return Ok(None);
        };
        let octal = text.strip_prefix("0o").or_else(|| text.strip_prefix('0'));
        let mode = match octal {
            Some("") => Ok(0),
            Some(digits) => u32::from_str_radix(digits, 8),
            None => text.parse(),
        };
        Ok(Some(
            mode.with_context(|| format!("invalid {key} {text:?}"))?,
        ))
    }

    fn bytes(&mut self, key: &str) -> Result<Option<i64>> {
        let Some(text) = self.text(key) else {
            return Ok(None);
        };
        if text == "-1" {
            return Ok(Some(-1));
        }
        Ok(Some(i64::try_from(units::bytes(&text)?)?))
    }

    fn list(&mut self, key: &str) -> Vec<String> {
        strings(self.take(key).as_ref())
    }

    fn items(&mut self, key: &str) -> Vec<Fields> {
        match self.take(key) {
            Some(Value::Sequence(items)) => items.into_iter().filter_map(fields).collect(),
            _ => Vec::new(),
        }
    }

    fn inner(&mut self, key: &str) -> Fields {
        self.take(key)
            .and_then(fields)
            .unwrap_or(Fields(Mapping::new()))
    }

    /// Name and value pairs, such as labels. Null values stay null.
    fn pairs(&mut self, key: &str) -> BTreeMap<String, Option<String>> {
        let Some(Value::Mapping(entries)) = self.take(key) else {
            return BTreeMap::new();
        };
        entries
            .iter()
            .filter_map(|(key, value)| Some((key.as_str()?.to_owned(), scalar(value))))
            .collect()
    }

    fn options(&mut self, key: &str) -> BTreeMap<String, String> {
        self.pairs(key)
            .into_iter()
            .map(|(key, value)| (key, value.unwrap_or_default()))
            .collect()
    }

    fn finish(self, at: &str) -> Result<()> {
        let left: Vec<String> = self
            .0
            .iter()
            .filter(|(_, value)| {
                !value.is_null()
                    && !value.as_sequence().is_some_and(Vec::is_empty)
                    && !value.as_mapping().is_some_and(Mapping::is_empty)
            })
            .filter_map(|(key, _)| key.as_str())
            .filter(|key| !key.starts_with("x-"))
            .map(|key| format!("{at}{key}"))
            .collect();
        ensure!(
            left.is_empty(),
            "Bolt does not support {} yet",
            left.join(", ")
        );
        Ok(())
    }
}

fn fields(value: Value) -> Option<Fields> {
    match value {
        Value::Mapping(entries) => Some(Fields(entries)),
        _ => None,
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    let items = value.and_then(Value::as_sequence);
    items.into_iter().flatten().filter_map(scalar).collect()
}

/// Set a field unless it is empty. The engine applies its own default then.
fn put(body: &mut Map<String, Json>, key: &str, value: impl Into<Json>) {
    let value = value.into();
    let empty = match &value {
        Json::Null => true,
        Json::String(text) => text.is_empty(),
        Json::Array(items) => items.is_empty(),
        Json::Object(entries) => entries.is_empty(),
        _ => false,
    };
    if !empty {
        body.insert(key.into(), value);
    }
}

fn nanoseconds(text: &str) -> Result<i64> {
    Ok(i64::try_from(units::duration(text)?.as_nanos())?)
}

impl Request {
    /// `environment` is final, with values from files. `name` is the name of
    /// the container.
    pub fn new(
        service: &str,
        name: &str,
        definition: &Mapping,
        environment: &Variables,
        names: &Names,
    ) -> Result<Self> {
        let mut from = Fields(definition.clone());
        let mut out = Self::default();
        // Other commands deal with these.
        for key in [
            "attach",
            "build",
            "container_name",
            "depends_on",
            "develop",
            "env_file",
            "post_start",
            "profiles",
            "pull_policy",
            "scale",
        ] {
            from.take(key);
        }
        let mut body = Map::new();
        let mut host = Map::new();
        out.process(&mut from, environment, &mut body)?;
        out.resources(&mut from, &mut host)?;
        out.isolation(&mut from, &mut host)?;
        out.mounts(&mut from, names, &mut host)?;
        out.networks(service, name, &mut from, names, &mut body, &mut host)?;
        out.ports(&mut from, &mut body, &mut host)?;
        from.finish("")?;
        body.insert("HostConfig".into(), host.into());
        out.body = body.into();
        Ok(out)
    }

    fn process(
        &mut self,
        from: &mut Fields,
        environment: &Variables,
        body: &mut Map<String, Json>,
    ) -> Result<()> {
        for (key, field) in [
            ("image", "Image"),
            ("hostname", "Hostname"),
            ("domainname", "Domainname"),
            ("user", "User"),
            ("working_dir", "WorkingDir"),
            ("stop_signal", "StopSignal"),
        ] {
            put(body, field, from.text(key));
        }
        self.platform = from.text("platform");
        for (key, field) in [("tty", "Tty"), ("stdin_open", "OpenStdin")] {
            put(body, field, from.flag(key));
        }
        // An empty list clears the image's own command, so keep it.
        for (key, field) in [("command", "Cmd"), ("entrypoint", "Entrypoint")] {
            if let Some(words) = from.take(key) {
                body.insert(field.into(), strings(Some(&words)).into());
            }
        }
        let declared = from.pairs("environment");
        let mut env: Vec<String> = environment
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        // A bare name removes the image's value.
        env.extend(
            declared
                .into_keys()
                .filter(|name| !environment.contains_key(name)),
        );
        put(body, "Env", env);
        put(body, "Labels", json!(from.options("labels")));
        if let Some(grace) = from.text("stop_grace_period") {
            let seconds = units::duration(&grace)?.as_secs_f64().ceil();
            put(body, "StopTimeout", seconds as i64);
        }
        put(body, "Healthcheck", health(&mut from.inner("healthcheck"))?);
        Ok(())
    }

    fn resources(&mut self, from: &mut Fields, host: &mut Map<String, Json>) -> Result<()> {
        let mut deploy = from.inner("deploy");
        let mut resources = deploy.inner("resources");
        let mut limits = resources.inner("limits");
        let mut reserved = resources.inner("reservations");
        reserved.take("cpus");
        for key in [
            "endpoint_mode",
            "labels",
            "mode",
            "placement",
            "rollback_config",
            "update_config",
        ] {
            if let Some(value) = deploy.take(key) {
                let empty = value.as_mapping().is_some_and(Mapping::is_empty);
                if !empty && key != "labels" {
                    self.warnings
                        .push(format!("deploy.{key} has no effect outside a cluster"));
                }
            }
        }
        deploy.take("replicas");
        if let Some(policy) = deploy.take("restart_policy").and_then(fields) {
            self.restart = restart_policy(policy, &mut self.warnings)?;
        }
        deploy.finish("deploy.")?;
        for (key, field) in [
            ("cpu_shares", "CpuShares"),
            ("cpu_quota", "CpuQuota"),
            ("cpu_period", "CpuPeriod"),
            ("mem_swappiness", "MemorySwappiness"),
            ("oom_score_adj", "OomScoreAdj"),
        ] {
            put(host, field, from.int(key)?);
        }
        for (key, field) in [
            ("cpu_rt_runtime", "CpuRealtimeRuntime"),
            ("cpu_rt_period", "CpuRealtimePeriod"),
        ] {
            let micros = |text: String| -> Result<i64> {
                match text.parse::<i64>() {
                    Ok(micros) => Ok(micros),
                    Err(_) => Ok(i64::try_from(units::duration(&text)?.as_micros())?),
                }
            };
            put(host, field, from.text(key).map(micros).transpose()?);
        }
        put(host, "CpusetCpus", from.text("cpuset"));
        let cpus = from.text("cpus").or(limits.text("cpus"));
        let cpus = cpus.map(|text| text.parse::<f64>()).transpose()?;
        put(host, "NanoCpus", cpus.map(|n| (n * 1e9).round() as i64));
        let memory = limits.bytes("memory")?;
        put(host, "Memory", from.bytes("mem_limit")?.or(memory));
        let memory = reserved.bytes("memory")?;
        let direct = from.bytes("mem_reservation")?;
        put(host, "MemoryReservation", direct.or(memory));
        put(host, "MemorySwap", from.bytes("memswap_limit")?);
        let pids = limits.int("pids")?;
        put(host, "PidsLimit", from.int("pids_limit")?.or(pids));
        put(host, "ShmSize", from.bytes("shm_size")?);
        put(host, "OomKillDisable", from.flag("oom_kill_disable"));
        put(host, "Ulimits", ulimits(from.take("ulimits"))?);
        block_io(from.inner("blkio_config"), host)?;
        let mut devices = from.items("gpus");
        for gpu in &mut devices {
            // Asking for GPUs implies the capability.
            let mut wanted = strings(gpu.0.get("capabilities"));
            if !wanted.iter().any(|name| name == "gpu") {
                wanted.push("gpu".into());
            }
            let wanted = wanted.into_iter().map(Value::from).collect();
            gpu.0.insert("capabilities".into(), Value::Sequence(wanted));
        }
        devices.extend(reserved.items("devices"));
        let devices = devices.into_iter().map(device_request);
        put(host, "DeviceRequests", devices.collect::<Result<Vec<_>>>()?);
        limits.finish("deploy.resources.limits.")?;
        reserved.finish("deploy.resources.reservations.")?;
        resources.finish("deploy.resources.")
    }

    fn isolation(&mut self, from: &mut Fields, host: &mut Map<String, Json>) -> Result<()> {
        for (key, field) in [
            ("cap_add", "CapAdd"),
            ("cap_drop", "CapDrop"),
            ("security_opt", "SecurityOpt"),
            ("group_add", "GroupAdd"),
            ("device_cgroup_rules", "DeviceCgroupRules"),
            ("dns", "Dns"),
            ("dns_opt", "DnsOptions"),
            ("dns_search", "DnsSearch"),
        ] {
            put(host, field, from.list(key));
        }
        for (key, field) in [
            ("privileged", "Privileged"),
            ("read_only", "ReadonlyRootfs"),
            ("init", "Init"),
        ] {
            put(host, field, from.flag(key));
        }
        for (key, field) in [
            ("cgroup", "CgroupnsMode"),
            ("cgroup_parent", "CgroupParent"),
            ("runtime", "Runtime"),
            ("userns_mode", "UsernsMode"),
            ("uts", "UTSMode"),
        ] {
            put(host, field, from.text(key));
        }
        for (key, field, peer) in [("ipc", "IpcMode", Peer::Ipc), ("pid", "PidMode", Peer::Pid)] {
            if let Some(mode) = from.text(key) {
                match mode.strip_prefix("service:") {
                    Some(service) => self.peers.push((peer, service.to_owned())),
                    None => put(host, field, mode),
                }
            }
        }
        for (key, field) in [
            ("annotations", "Annotations"),
            ("storage_opt", "StorageOpt"),
            ("sysctls", "Sysctls"),
        ] {
            put(host, field, json!(from.options(key)));
        }
        let hosts = from.list("extra_hosts");
        let hosts = hosts.iter().map(|entry| entry.replacen('=', ":", 1));
        put(host, "ExtraHosts", hosts.collect::<Vec<_>>());
        let mut logging = from.inner("logging");
        if !logging.0.is_empty() {
            let driver = logging.text("driver").unwrap_or_default();
            let options = logging.options("options");
            put(
                host,
                "LogConfig",
                json!({"Type": driver, "Config": options}),
            );
        }
        let mut devices = Vec::new();
        for mut device in from.items("devices") {
            let source = device.text("source").context("a device needs a source")?;
            devices.push(json!({
                "PathInContainer": device.text("target").unwrap_or_else(|| source.clone()),
                "PathOnHost": source,
                "CgroupPermissions": device.text("permissions").unwrap_or_else(|| "rwm".into()),
            }));
        }
        put(host, "Devices", devices);
        if let Some(policy) = from.text("restart").or(self.restart.take()) {
            let (name, count) = policy.split_once(':').unwrap_or((&policy, "0"));
            let count: u32 = count
                .parse()
                .with_context(|| format!("invalid restart policy {policy:?}"))?;
            put(
                host,
                "RestartPolicy",
                json!({"Name": name, "MaximumRetryCount": count}),
            );
        }
        // Only meaningful for Windows containers.
        if from.text("isolation").is_some_and(|mode| mode != "default") {
            bail!("isolation is a setting for Windows containers");
        }
        Ok(())
    }

    fn mounts(
        &mut self,
        from: &mut Fields,
        names: &Names,
        host: &mut Map<String, Json>,
    ) -> Result<()> {
        let mut tmpfs = BTreeMap::new();
        for entry in from.list("tmpfs") {
            let (path, options) = entry.split_once(':').unwrap_or((&entry, ""));
            tmpfs.insert(path.to_owned(), options.to_owned());
        }
        put(host, "Tmpfs", json!(tmpfs));
        let mut mounts = Vec::new();
        for mount in from.items("volumes") {
            mounts.push(self::mount(mount, names)?);
        }
        for (section, mode) in [("secrets", 0o400), ("configs", 0o444)] {
            for mut file in from.items(section) {
                let key = file.text("source").context("missing source")?;
                let target = file.text("target").context("missing target")?;
                let id = |text: Option<String>| text.map_or(Ok(0), |text| text.parse::<u64>());
                let (uid, gid) = (id(file.text("uid"))?, id(file.text("gid"))?);
                let mode = file.mode("mode")?.unwrap_or(mode);
                let stored = names.files.get(&(section, key.clone()));
                match stored.with_context(|| format!("{section}: undefined {key:?}"))? {
                    Stored::File(path) => mounts.push(json!({
                        "Type": "bind", "Source": path, "Target": target, "ReadOnly": true,
                        "BindOptions": {},
                    })),
                    Stored::Content(content) => self.uploads.push(Upload {
                        target,
                        content: content.clone(),
                        mode,
                        uid,
                        gid,
                    }),
                }
                file.finish(&format!("{section}."))?;
            }
        }
        put(host, "Mounts", mounts);
        let mut containers = Vec::new();
        for source in from.list("volumes_from") {
            match source.strip_prefix("container:") {
                Some(container) => containers.push(container.to_owned()),
                None => self.peers.push((Peer::Volumes, source)),
            }
        }
        put(host, "VolumesFrom", containers);
        Ok(())
    }

    fn networks(
        &mut self,
        service: &str,
        name: &str,
        from: &mut Fields,
        names: &Names,
        body: &mut Map<String, Json>,
        host: &mut Map<String, Json>,
    ) -> Result<()> {
        let mac = from.text("mac_address");
        let links = from.list("links");
        let mode = from.text("network_mode");
        let joined = match from.take("networks") {
            Some(Value::Mapping(networks)) => networks,
            _ => Mapping::new(),
        };
        let external = from.list("external_links");
        if let Some(mode) = mode {
            match mode.strip_prefix("service:") {
                Some(peer) => self.peers.push((Peer::Network, peer.to_owned())),
                None => put(host, "NetworkMode", mode),
            }
            put(body, "MacAddress", mac);
            put(host, "Links", [links, external].concat());
            return Ok(());
        }
        let mut endpoints = Vec::new();
        let joined = if joined.is_empty() {
            Mapping::from_iter([("default".into(), Value::Null)])
        } else {
            joined
        };
        for (key, settings) in joined {
            let key = key.as_str().context("invalid network name")?.to_owned();
            let network = names
                .networks
                .get(&key)
                .with_context(|| format!("undefined network {key:?}"))?;
            let mut settings = fields(settings).unwrap_or(Fields(Mapping::new()));
            let priority = settings.int("priority")?.unwrap_or(0);
            let mut aliases = vec![name.to_owned(), service.to_owned()];
            for alias in settings.list("aliases") {
                if !aliases.contains(&alias) {
                    aliases.push(alias);
                }
            }
            let mut endpoint = Map::new();
            put(&mut endpoint, "Aliases", aliases);
            let mut addresses = Map::new();
            put(&mut addresses, "IPv4Address", settings.text("ipv4_address"));
            put(&mut addresses, "IPv6Address", settings.text("ipv6_address"));
            put(
                &mut addresses,
                "LinkLocalIPs",
                settings.list("link_local_ips"),
            );
            put(&mut endpoint, "IPAMConfig", addresses);
            let own = settings.text("mac_address").or_else(|| mac.clone());
            put(&mut endpoint, "MacAddress", own);
            put(&mut endpoint, "GwPriority", settings.int("gw_priority")?);
            let mut options = settings.options("driver_opts");
            if let Some(interface) = settings.text("interface_name") {
                options.insert("com.docker.network.endpoint.ifname".into(), interface);
            }
            put(&mut endpoint, "DriverOpts", json!(options));
            let mut linked: Vec<String> = links
                .iter()
                .map(|link| {
                    let (peer, alias) = link.split_once(':').unwrap_or((link, link));
                    format!("{}-{peer}-1:{alias}", names.project)
                })
                .collect();
            linked.extend(external.iter().cloned());
            put(&mut endpoint, "Links", linked);
            settings.finish(&format!("networks.{key}."))?;
            endpoints.push((-priority, network.clone(), endpoint));
        }
        // The first network is the primary one.
        endpoints.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        put(host, "NetworkMode", endpoints[0].1.clone());
        let endpoints: Map<String, Json> = endpoints
            .into_iter()
            .map(|(_, network, endpoint)| (network, endpoint.into()))
            .collect();
        put(
            body,
            "NetworkingConfig",
            json!({ "EndpointsConfig": endpoints }),
        );
        Ok(())
    }

    fn ports(
        &mut self,
        from: &mut Fields,
        body: &mut Map<String, Json>,
        host: &mut Map<String, Json>,
    ) -> Result<()> {
        let mut exposed = Map::new();
        for port in from.list("expose") {
            let (range, protocol) = port.split_once('/').unwrap_or((&port, "tcp"));
            let (first, last) = range.split_once('-').unwrap_or((range, range));
            let (first, last): (u16, u16) = (first.parse()?, last.parse()?);
            for port in first..=last {
                exposed.insert(format!("{port}/{protocol}"), json!({}));
            }
        }
        let mut bindings: BTreeMap<String, Vec<Json>> = BTreeMap::new();
        for mut port in from.items("ports") {
            let target = port.int("target")?.context("a port needs a target")?;
            let protocol = port.text("protocol").unwrap_or_else(|| "tcp".into());
            let key = format!("{target}/{protocol}");
            exposed.insert(key.clone(), json!({}));
            bindings.entry(key).or_default().push(json!({
                "HostIp": port.text("host_ip").unwrap_or_default(),
                "HostPort": port.text("published").unwrap_or_default(),
            }));
            for key in ["mode", "name", "app_protocol"] {
                port.take(key);
            }
            port.finish("ports.")?;
        }
        put(body, "ExposedPorts", exposed);
        put(host, "PortBindings", json!(bindings));
        Ok(())
    }
}

fn restart_policy(mut from: Fields, warnings: &mut Vec<String>) -> Result<Option<String>> {
    let attempts = from.int("max_attempts")?;
    for key in ["delay", "window"] {
        if from.take(key).is_some() {
            warnings.push(format!("deploy.restart_policy.{key} has no effect"));
        }
    }
    let condition = from.text("condition");
    from.finish("deploy.restart_policy.")?;
    Ok(Some(match condition.as_deref() {
        Some("none") => "no".into(),
        Some("on-failure") => format!("on-failure:{}", attempts.unwrap_or(0)),
        None | Some("any") => "always".into(),
        Some(other) => bail!("unknown restart condition {other:?}"),
    }))
}

fn health(from: &mut Fields) -> Result<Json> {
    if from.0.is_empty() {
        return Ok(Json::Null);
    }
    if from.flag("disable") == Some(true) {
        return Ok(json!({"Test": ["NONE"]}));
    }
    let mut out = Map::new();
    put(&mut out, "Test", from.list("test"));
    for (key, field) in [
        ("interval", "Interval"),
        ("timeout", "Timeout"),
        ("start_period", "StartPeriod"),
        ("start_interval", "StartInterval"),
    ] {
        let value = from.text(key).map(|text| nanoseconds(&text));
        put(&mut out, field, value.transpose()?);
    }
    put(&mut out, "Retries", from.int("retries")?);
    Ok(out.into())
}

fn ulimits(value: Option<Value>) -> Result<Vec<Json>> {
    let Some(Value::Mapping(entries)) = value else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (name, limit) in entries {
        let name = name.as_str().unwrap_or_default().to_owned();
        let (soft, hard) = match fields(limit.clone()) {
            Some(mut pair) => (pair.int("soft")?, pair.int("hard")?),
            None => (limit.as_i64(), limit.as_i64()),
        };
        out.push(json!({"Name": name, "Soft": soft, "Hard": hard}));
    }
    Ok(out)
}

fn block_io(mut from: Fields, host: &mut Map<String, Json>) -> Result<()> {
    put(host, "BlkioWeight", from.int("weight")?);
    let mut weights = Vec::new();
    for mut device in from.items("weight_device") {
        weights.push(json!({"Path": device.text("path"), "Weight": device.int("weight")?}));
    }
    put(host, "BlkioWeightDevice", weights);
    for (key, field) in [
        ("device_read_bps", "BlkioDeviceReadBps"),
        ("device_read_iops", "BlkioDeviceReadIOps"),
        ("device_write_bps", "BlkioDeviceWriteBps"),
        ("device_write_iops", "BlkioDeviceWriteIOps"),
    ] {
        let mut rates = Vec::new();
        for mut device in from.items(key) {
            rates.push(json!({"Path": device.text("path"), "Rate": device.bytes("rate")?}));
        }
        put(host, field, rates);
    }
    from.finish("blkio_config.")
}

fn device_request(mut from: Fields) -> Result<Json> {
    let ids = from.list("device_ids");
    let count = from.int("count")?;
    ensure!(
        ids.is_empty() || count.is_none(),
        "device_ids and count exclude each other"
    );
    let count = count.unwrap_or(if ids.is_empty() { -1 } else { 0 });
    let out = json!({
        "Driver": from.text("driver").unwrap_or_default(),
        "Count": count,
        "DeviceIDs": ids,
        "Capabilities": [from.list("capabilities")],
        "Options": from.options("options"),
    });
    from.finish("devices.")?;
    Ok(out)
}

fn mount(mut from: Fields, names: &Names) -> Result<Json> {
    let kind = from.text("type").context("a mount needs a type")?;
    let target = from.text("target").context("a mount needs a target")?;
    let at = format!("volume {target}: ");
    let mut out = Map::new();
    put(&mut out, "Type", kind.as_str());
    put(&mut out, "Target", target);
    put(&mut out, "ReadOnly", from.flag("read_only"));
    put(&mut out, "Consistency", from.text("consistency"));
    let source = from.text("source");
    let source = match (kind.as_str(), source) {
        ("volume", Some(key)) => {
            let name = names.volumes.get(&key);
            Some(name.with_context(|| format!("{at}undefined volume {key:?}"))?).cloned()
        }
        (_, source) => source,
    };
    put(&mut out, "Source", source);
    let explicit = from.0.contains_key("bind");
    let mut bind = from.inner("bind");
    let mut volume = from.inner("volume");
    let mut tmpfs = from.inner("tmpfs");
    let mut image = from.inner("image");
    match kind.as_str() {
        "bind" => {
            let mut options = Map::new();
            put(&mut options, "Propagation", bind.text("propagation"));
            let create = bind.flag("create_host_path").unwrap_or(explicit);
            put(&mut options, "CreateMountpoint", create.then_some(true));
            match bind.text("recursive").as_deref() {
                None | Some("enabled") => (),
                Some("disabled") => put(&mut options, "NonRecursive", true),
                Some("writable") => put(&mut options, "ReadOnlyNonRecursive", true),
                Some("readonly") => put(&mut options, "ReadOnlyForceRecursive", true),
                Some(other) => bail!("{at}unknown recursive mode {other:?}"),
            }
            // There is no SELinux label to change on most hosts.
            bind.take("selinux");
            out.insert("BindOptions".into(), options.into());
        }
        "volume" => {
            let mut options = Map::new();
            put(&mut options, "NoCopy", volume.flag("nocopy"));
            put(&mut options, "Subpath", volume.text("subpath"));
            put(&mut options, "Labels", json!(volume.options("labels")));
            out.insert("VolumeOptions".into(), options.into());
        }
        "tmpfs" => {
            let mut options = Map::new();
            put(&mut options, "SizeBytes", tmpfs.bytes("size")?);
            put(&mut options, "Mode", tmpfs.mode("mode")?);
            out.insert("TmpfsOptions".into(), options.into());
        }
        "image" => {
            let mut options = Map::new();
            put(&mut options, "Subpath", image.text("subpath"));
            out.insert("ImageOptions".into(), options.into());
        }
        _ => (),
    }
    for (rest, name) in [
        (bind, "bind."),
        (volume, "volume."),
        (tmpfs, "tmpfs."),
        (image, "image."),
    ] {
        rest.finish(&format!("{at}{name}"))?;
    }
    from.finish(&at)?;
    Ok(out.into())
}

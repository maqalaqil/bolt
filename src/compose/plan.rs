//! Turn a loaded project into jobs for the current runtime. A setting that
//! Bolt cannot honor stops `up` here. Settings without any effect on a local
//! run become warnings.
use super::{
    build::{Build, Builds, Secret},
    dotenv::{self, Variables},
    load::{Loaded, Source},
    storage::{self, Mount},
    template::Missing,
    units,
};
use crate::{api::signals, health, image, job_from, mounts, network, runtime, supervisor};
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};
use yaml_serde::Value;

pub(super) type Environments = BTreeMap<String, Variables>;
pub(super) type Rest = BTreeMap<String, Value>;

#[derive(Deserialize)]
pub(super) struct Project {
    pub services: BTreeMap<String, Service>,
    #[serde(default)]
    pub volumes: BTreeMap<String, Resource>,
    #[serde(default)]
    networks: BTreeMap<String, Resource>,
    #[serde(default)]
    secrets: BTreeMap<String, Secret>,
    #[serde(skip)]
    pub builds: Builds,
}

#[derive(Deserialize)]
pub(super) struct Resource {
    name: String,
    #[serde(default)]
    external: bool,
    driver: Option<String>,
    internal: Option<bool>,
    #[serde(flatten)]
    rest: Rest,
}

#[derive(Deserialize)]
pub(super) struct Dependency {
    pub condition: String,
    #[serde(default)]
    restart: bool,
}

#[derive(Deserialize)]
struct Port {
    host_ip: Option<String>,
    target: i64,
    published: Option<String>,
    protocol: String,
    #[serde(flatten)]
    rest: Rest,
}

#[derive(Deserialize)]
struct EnvFile {
    path: PathBuf,
    required: Option<bool>,
    format: Option<String>,
}

#[derive(Default, Deserialize)]
struct Attachment {
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(flatten)]
    rest: Rest,
}

#[derive(Default, Deserialize)]
struct Deploy {
    replicas: Option<i64>,
    #[serde(default)]
    resources: Resources,
    #[serde(flatten)]
    rest: Rest,
}

#[derive(Default, Deserialize)]
struct Resources {
    #[serde(default)]
    limits: Limits,
    #[serde(default)]
    reservations: Reservations,
}

#[derive(Default, Deserialize)]
struct Reservations {
    memory: Option<String>,
    #[serde(flatten)]
    rest: Rest,
}

#[derive(Default, Deserialize)]
struct Limits {
    cpus: Option<f64>,
    memory: Option<String>,
    pids: Option<i64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Ulimit {
    Both(i64),
    Pair { soft: i64, hard: i64 },
}

#[derive(Deserialize)]
pub(super) struct Service {
    image: Option<String>,
    pub build: Option<Build>,
    #[serde(default)]
    volumes: Vec<Mount>,
    #[serde(default)]
    tmpfs: Vec<String>,
    #[serde(default)]
    ports: Vec<Port>,
    command: Option<Vec<String>>,
    entrypoint: Option<Vec<String>>,
    #[serde(default)]
    pub depends_on: BTreeMap<String, Dependency>,
    healthcheck: Option<health::Config>,
    restart: Option<String>,
    stop_signal: Option<String>,
    stop_grace_period: Option<String>,
    #[serde(default)]
    env_file: Vec<EnvFile>,
    #[serde(default)]
    environment: BTreeMap<String, Option<String>>,
    working_dir: Option<String>,
    hostname: Option<String>,
    domainname: Option<String>,
    #[serde(default)]
    dns: Vec<String>,
    #[serde(default)]
    dns_search: Vec<String>,
    #[serde(default)]
    dns_opt: Vec<String>,
    #[serde(default)]
    extra_hosts: Vec<String>,
    user: Option<String>,
    #[serde(default)]
    group_add: Vec<String>,
    #[serde(default)]
    cap_add: Vec<String>,
    #[serde(default)]
    cap_drop: Vec<String>,
    #[serde(default)]
    security_opt: Vec<String>,
    #[serde(default)]
    privileged: bool,
    mem_limit: Option<String>,
    mem_reservation: Option<String>,
    memswap_limit: Option<String>,
    cpus: Option<f64>,
    cpu_period: Option<i64>,
    cpu_quota: Option<i64>,
    cpu_shares: Option<i64>,
    cpuset: Option<String>,
    pids_limit: Option<i64>,
    shm_size: Option<String>,
    #[serde(default)]
    ulimits: BTreeMap<String, Ulimit>,
    #[serde(default)]
    read_only: bool,
    #[serde(default)]
    init: bool,
    network_mode: Option<String>,
    networks: Option<BTreeMap<String, Option<Attachment>>>,
    scale: Option<i64>,
    #[serde(default)]
    deploy: Deploy,
    #[serde(flatten)]
    rest: Rest,
}

/// Collects settings that cannot change how a local project runs.
#[derive(Default)]
pub(super) struct Notes(RefCell<BTreeSet<String>>);

impl Notes {
    pub fn add(&self, text: String) {
        self.0.borrow_mut().insert(text);
    }

    pub fn take(&self) -> BTreeSet<String> {
        self.0.take()
    }

    pub fn print(&self) {
        for note in self.take() {
            eprintln!("bolt: warning: {note}");
        }
    }

    /// Reject settings in `rest` except those without an effect here.
    pub(super) fn check(&self, at: &str, rest: &Rest, unused: &[&str]) -> Result<()> {
        let mut refused = Vec::new();
        for (field, value) in rest {
            let empty = match value {
                Value::Null => true,
                Value::Sequence(items) => items.is_empty(),
                Value::Mapping(entries) => entries.is_empty(),
                _ => false,
            };
            let separator = if at.is_empty() { "" } else { "." };
            if field.starts_with("x-") || empty {
                continue;
            } else if unused.contains(&field.as_str()) {
                self.add(format!("{at}{separator}{field} has no effect in Bolt yet"));
            } else {
                refused.push(format!("{at}{separator}{field}"));
            }
        }
        ensure!(
            refused.is_empty(),
            "Bolt does not support {} yet",
            refused.join(", ")
        );
        Ok(())
    }
}

pub(super) struct Step {
    pub name: String,
    pub image: String,
    pub job: runtime::Job,
    pub healthy: Vec<String>,
    pub completed: Vec<String>,
    pub health: health::Declared,
    pub stop_signal: Option<String>,
    pub stop_grace: Duration,
    pub restart: supervisor::Restart,
    /// Bind sources that Docker creates when they are missing.
    pub create: Vec<PathBuf>,
}

struct Inputs<'a> {
    dir: &'a Path,
    project: &'a Project,
    volumes: &'a BTreeMap<&'a str, String>,
    peers: &'a BTreeSet<&'a str>,
    notes: &'a Notes,
    environments: &'a Environments,
}

fn arguments(field: &str, values: &[String]) -> Result<Vec<OsString>> {
    ensure!(
        values.first().is_none_or(|value| !value.is_empty()),
        "{field} must start with a nonempty string"
    );
    Ok(values.iter().map(OsString::from).collect())
}

impl Service {
    fn peer(&self) -> Option<&str> {
        self.network_mode.as_deref()?.strip_prefix("service:")
    }

    fn requiring(&self, condition: &str) -> Vec<String> {
        self.depends_on
            .iter()
            .filter(|(_, dep)| dep.condition == condition)
            .map(|(name, _)| name.clone())
            .collect()
    }

    pub fn image(&self, project: &str, name: &str) -> String {
        self.image
            .clone()
            .unwrap_or_else(|| format!("{project}-{name}"))
    }

    fn network<'a>(
        &'a self,
        project: &Project,
        notes: &Notes,
    ) -> Result<(Option<&'a str>, &'a [String])> {
        if let Some(mode) = self.network_mode.as_deref() {
            ensure!(
                project.networks.is_empty() || !matches!(mode, "bridge" | "slirp"),
                "use networks to join the declared project bridge"
            );
            return Ok((Some(mode), &[]));
        }
        let (name, aliases): (&str, &[String]) = match &self.networks {
            Some(entries) => {
                ensure!(entries.len() == 1, "Bolt supports one network per service");
                let (name, attachment) = entries.first_key_value().context("missing network")?;
                if let Some(attachment) = attachment {
                    notes.check(&format!("networks.{name}"), &attachment.rest, &[])?;
                }
                let aliases = attachment.as_ref().map(|a| a.aliases.as_slice());
                (name, aliases.unwrap_or_default())
            }
            None => ("default", &[]),
        };
        let mode = match project.networks.get(name) {
            // Never infer outbound permission from a missing field.
            Some(network) => Some(
                if network.internal.with_context(|| {
                    format!("networks.{name}: set internal to true for a private bridge or false for outbound access")
                })? {
                    "bridge"
                } else {
                    "slirp"
                },
            ),
            None => None,
        };
        Ok((mode, aliases))
    }

    fn published(&self, notes: &Notes) -> Result<Vec<OsString>> {
        let mut args = Vec::new();
        for port in &self.ports {
            notes.check("ports", &port.rest, &["name", "mode", "app_protocol"])?;
            // Port zero asks for a free port, like a missing one.
            let published = port.published.as_deref().filter(|p| *p != "0");
            let spec = match (&port.host_ip, published) {
                (Some(ip), host) => {
                    let ip = ip.trim_start_matches('[').trim_end_matches(']');
                    let ip = if ip.contains(':') {
                        format!("[{ip}]")
                    } else {
                        ip.to_owned()
                    };
                    format!("{ip}:{}:{}", host.unwrap_or(""), port.target)
                }
                (None, Some(host)) => format!("{host}:{}", port.target),
                (None, None) => port.target.to_string(),
            };
            let spec = format!("{spec}/{}", port.protocol);
            args.extend(["--publish".into(), spec.into()]);
        }
        Ok(args)
    }

    fn environment(
        &self,
        source: &Source,
        missing: &Missing,
        budget: &mut usize,
    ) -> Result<Variables> {
        ensure!(
            self.env_file.len() <= 32,
            "at most 32 env_file entries per service"
        );
        let mut env = Variables::new();
        let mut remaining = dotenv::FILE_BYTES.min(*budget);
        let start = remaining;
        for file in &self.env_file {
            let raw = match file.format.as_deref() {
                None | Some("") => false,
                Some("raw") => true,
                Some(other) => bail!("unknown env_file format {other:?}"),
            };
            dotenv::load(
                &file.path,
                file.required.unwrap_or(true),
                raw,
                &mut env,
                &mut remaining,
                &|name| source.lookup(name),
                missing,
            )
            .context("env_file")?;
        }
        *budget -= start - remaining;
        for (name, value) in &self.environment {
            // A name that nobody set also hides a value from a file.
            match value {
                Some(value) => env.insert(name.clone(), value.clone()),
                None => env.remove(name),
            };
        }
        Ok(env)
    }

    fn limits(&self, notes: &Notes) -> Result<crate::limits::Limits> {
        let limits = &self.deploy.resources.limits;
        let reserved = &self.deploy.resources.reservations;
        notes.check("deploy.resources.reservations", &reserved.rest, &["cpus"])?;
        // Zero leaves these controls unset. A quota of -1 removes the cap.
        let positive = |n: Option<i64>| n.filter(|v| *v != 0).map(u64::try_from).transpose();
        let period = positive(self.cpu_period).context("invalid cpu_period")?;
        let quota = self.cpu_quota.filter(|n| *n != 0);
        let mut out = crate::limits::Limits {
            cpu_shares: positive(self.cpu_shares).context("invalid cpu_shares")?,
            cpuset_cpus: self.cpuset.clone().filter(|s| !s.is_empty()),
            ..Default::default()
        };
        if let Some(cpus) = self.cpus.or(limits.cpus).filter(|cpus| *cpus != 0.0) {
            ensure!(
                period.is_none() && quota.is_none(),
                "choose cpus or cpu_quota and cpu_period"
            );
            out.set_cpus(cpus)?;
        } else {
            out.cpu_period = period;
            out.cpu_quota = positive(quota.filter(|n| *n != -1)).context("invalid cpu_quota")?;
        }
        if let Some(pids) = self
            .pids_limit
            .or(limits.pids)
            .filter(|n| !matches!(n, -1 | 0))
        {
            out.pids = Some(u64::try_from(pids).context("invalid pids_limit")?);
        }
        if let Some(memory) = self.mem_limit.as_ref().or(limits.memory.as_ref()) {
            out.memory = Some(units::bytes(memory)?).filter(|bytes| *bytes > 0);
        }
        if let Some(total) = &self.memswap_limit {
            // The schema normalizes sizes to decimal bytes and preserves -1.
            let bytes = total.parse::<i64>().context("invalid memswap_limit")?;
            out.memory_swap = (bytes != 0).then_some(bytes);
        }
        if let Some(size) = self.mem_reservation.as_ref().or(reserved.memory.as_ref()) {
            out.reservation = Some(units::bytes(size)?).filter(|bytes| *bytes > 0);
        }
        if let Some(size) = &self.shm_size {
            out.shm = Some(units::bytes(size)?).filter(|bytes| *bytes > 0);
        }
        for (name, limit) in &self.ulimits {
            let (soft, hard) = match *limit {
                Ulimit::Both(value) => (value, value),
                Ulimit::Pair { soft, hard } => (soft, hard),
            };
            out.ulimits.push(crate::limits::Ulimit {
                name: name.clone(),
                soft,
                hard,
            });
        }
        out.validate()?;
        Ok(out)
    }

    fn configure_names(&self, job: &mut runtime::Job) -> Result<()> {
        if self.domainname.is_none()
            && self.dns.is_empty()
            && self.dns_search.is_empty()
            && self.dns_opt.is_empty()
            && self.extra_hosts.is_empty()
        {
            return Ok(());
        }
        let hidden = |path: &str| {
            job.mounts
                .iter()
                .any(|mount| Path::new(path).starts_with(mount.target()))
        };
        let mut dns = job.network.dns().clone();
        if let Some(domain) = &self.domainname {
            dns.domain = network::Dns::domain_name(domain).context("domainname")?;
        }
        if !self.dns.is_empty() {
            dns.servers = job.network.compose_servers(&self.dns).context("dns")?;
        }
        if !self.dns.is_empty() || !self.dns_search.is_empty() || !self.dns_opt.is_empty() {
            ensure!(
                job.network.bridged(),
                "dns_search and dns_opt require a project bridge"
            );
            ensure!(
                !hidden("/etc/resolv.conf"),
                "a mount hides /etc/resolv.conf needed for dns, dns_search or dns_opt"
            );
            network::Dns::check_words("dns_search", &self.dns_search)?;
            network::Dns::check_words("dns_opt", &self.dns_opt)?;
            dns.search.clone_from(&self.dns_search);
            dns.options.clone_from(&self.dns_opt);
        }
        if !self.extra_hosts.is_empty() {
            ensure!(
                self.peer().is_none(),
                "extra_hosts cannot be set when sharing another service's network"
            );
            ensure!(
                !hidden("/etc/hosts"),
                "a mount hides /etc/hosts needed for extra_hosts"
            );
        }
        for entry in &self.extra_hosts {
            ensure!(
                !entry.ends_with("=host-gateway"),
                "extra_hosts requires a literal IP address instead of host-gateway"
            );
            let (name, address) = crate::build::host(entry).context("extra_hosts")?;
            dns.hosts.push((name, Some(address)));
        }
        job.network.set_dns(dns);
        Ok(())
    }

    fn job(&self, name: &str, context: &Inputs) -> Result<Job> {
        let notes = context.notes;
        let mut rest = self.rest.clone();
        // Loading the project has already selected the services.
        rest.remove("profiles");
        notes.check(
            "",
            &rest,
            &[
                "annotations",
                "attach",
                "container_name",
                "develop",
                "expose",
                "labels",
                "logging",
                "pull_policy",
            ],
        )?;
        notes.check(
            "deploy",
            &self.deploy.rest,
            &[
                "endpoint_mode",
                "labels",
                "mode",
                "placement",
                "restart_policy",
                "rollback_config",
                "update_config",
            ],
        )?;
        if self.depends_on.values().any(|peer| peer.restart) {
            notes.add("depends_on.restart has no effect in Bolt yet".into());
        }
        ensure!(
            self.scale.or(self.deploy.replicas).unwrap_or(1) == 1,
            "Bolt runs one replica per service"
        );
        let command = self.command.as_deref().unwrap_or_default();
        ensure!(
            !self.entrypoint.as_ref().is_some_and(Vec::is_empty) || !command.is_empty(),
            "clearing entrypoint requires a command"
        );
        let mut args = Vec::<OsString>::new();
        let shared = context.peers.contains(name);
        let (mode, aliases) = self.network(context.project, notes)?;
        if shared || self.peer().is_some() {
            ensure!(
                self.peer().is_none() || self.ports.is_empty(),
                "publish ports on the network owner"
            );
            ensure!(
                !shared || matches!(mode, None | Some("loopback")),
                "service: sharing requires a private loopback owner"
            );
            args.push("--network=loopback".into());
        } else if let Some(mode) = mode {
            args.push(format!("--network={mode}").into());
        }
        args.extend(self.published(notes)?);
        let mut create = Vec::new();
        for mount in &self.volumes {
            args.extend(mount.arguments(context.volumes, notes, &mut create)?);
        }
        for mount in &self.tmpfs {
            args.extend(["--tmpfs".into(), mount.into()]);
        }
        for (flag, on) in [
            ("--read-only", self.read_only),
            ("--init", self.init),
            ("--privileged", self.privileged),
        ] {
            if on {
                args.push(flag.into());
            }
        }
        for (flag, field) in [
            ("-w", &self.working_dir),
            ("--hostname", &self.hostname),
            ("--user", &self.user),
        ] {
            if let Some(value) = field {
                args.extend([flag.into(), value.into()]);
            }
        }
        for (flag, values) in [
            ("--cap-add", &self.cap_add),
            ("--cap-drop", &self.cap_drop),
            ("--group-add", &self.group_add),
        ] {
            for value in values {
                args.extend([flag.into(), value.into()]);
            }
        }
        for option in &self.security_opt {
            let option = runtime::seccomp::relative_to(context.dir, option);
            args.extend(["--security-opt".into(), option]);
        }
        for (key, value) in &context.environments[name] {
            args.extend(["-e".into(), format!("{key}={value}").into()]);
        }
        // The image only marks the end of the options here.
        args.push("compose".into());
        args.extend(arguments("command", command)?);
        let mut job = job_from(args)?.1;
        job.network.service_names(name, aliases)?;
        self.configure_names(&mut job)?;
        job.entrypoint = self
            .entrypoint
            .as_deref()
            .map(|values| arguments("entrypoint", values))
            .transpose()?;
        job.clear_cmd =
            job.entrypoint.is_some() || self.command.as_ref().is_some_and(Vec::is_empty);
        job.limits = self.limits(notes)?;
        Ok(Job { job, create })
    }
}

struct Job {
    job: runtime::Job,
    create: Vec<PathBuf>,
}

impl Project {
    pub fn new(loaded: &Loaded) -> Result<Self> {
        Self::with_build_settings(loaded, |_| {})
    }

    pub fn with_build_settings(loaded: &Loaded, apply: impl Fn(&mut Build)) -> Result<Self> {
        let root = super::load::used(&loaded.root);
        let mut project: Self =
            yaml_serde::from_value(Value::Mapping(root)).context("unexpected Compose structure")?;
        for build in project
            .services
            .values_mut()
            .filter_map(|s| s.build.as_mut())
        {
            apply(build);
        }
        project.builds = Builds::new(&project.services, &project.secrets, loaded);
        // Optional dependencies may belong to an inactive profile.
        let names: BTreeSet<String> = project.services.keys().cloned().collect();
        for service in project.services.values_mut() {
            service.depends_on.retain(|name, _| names.contains(name));
        }
        Ok(project)
    }

    /// Keep the named services and, unless they go alone, what they need.
    pub fn select(&mut self, names: &[String], alone: bool) {
        if names.is_empty() {
            return;
        }
        let mut wanted = BTreeSet::new();
        let mut open: Vec<String> = names.to_vec();
        while let Some(name) = open.pop() {
            if let Some(service) = self.services.get(&name).filter(|_| !alone) {
                let new = service
                    .depends_on
                    .keys()
                    .filter(|peer| !wanted.contains(*peer));
                open.extend(new.cloned());
            }
            wanted.insert(name);
        }
        self.services.retain(|name, _| wanted.contains(name));
        for service in self.services.values_mut() {
            service.depends_on.retain(|name, _| wanted.contains(name));
        }
    }

    /// Read every environment file. A problem in one invalidates the project.
    pub fn environments(&self, source: &Source) -> Result<Environments> {
        let missing = Missing::default();
        let mut budget = dotenv::PROJECT_BYTES;
        let out = self
            .services
            .iter()
            .map(|(name, service)| {
                let env = service
                    .environment(source, &missing, &mut budget)
                    .with_context(|| format!("service {name}"))?;
                Ok((name.clone(), env))
            })
            .collect::<Result<_>>()?;
        missing.warn();
        Ok(out)
    }

    /// Stored names of the declared volumes, and whether each must exist.
    fn stored_volumes(&self, loaded: &Loaded, legacy: &Legacy) -> Result<Volumes<'_>> {
        let mut names = BTreeMap::new();
        let mut external = BTreeMap::new();
        for (key, volume) in &self.volumes {
            mounts::validate_name(key)?;
            let unsupported = !matches!(volume.driver.as_deref(), None | Some("local"));
            ensure!(
                !unsupported,
                "volumes.{key}: Bolt supports the local driver only"
            );
            let mut rest = volume.rest.clone();
            let declared = storage::declared(&mut rest, &loaded.dir)
                .with_context(|| format!("volumes.{key}"))?;
            Notes::default().check(&format!("volumes.{key}"), &rest, &[])?;
            let mut actual = volume.name.clone();
            if !volume.external && actual == format!("{}_{key}", loaded.name) {
                actual = legacy.volume(key, actual);
            }
            mounts::validate_name(&actual)?;
            // A second alias must not be allowed to create an external
            // volume before the service that requires its existing data.
            ensure!(
                external
                    .insert(actual.clone(), (volume.external, declared))
                    .is_none_or(|(policy, _)| policy == volume.external),
                "volume {actual:?} cannot be both external and project-managed"
            );
            names.insert(key.as_str(), actual);
        }
        Ok((names, external))
    }

    pub fn plan(
        &self,
        loaded: &Loaded,
        environments: &Environments,
        legacy: &Legacy,
        notes: &Notes,
    ) -> Result<Vec<Step>> {
        ensure!(
            self.networks.len() <= 1,
            "Bolt supports one project network"
        );
        for (name, network) in &self.networks {
            mounts::validate_name(name)?;
            ensure!(
                !network.external && matches!(network.driver.as_deref(), None | Some("bridge")),
                "networks.{name}: Bolt supports project networks with the bridge driver only"
            );
            notes.check(
                &format!("networks.{name}"),
                &network.rest,
                &["labels", "attachable"],
            )?;
        }
        let (volumes, external) = self.stored_volumes(loaded, legacy)?;
        let peers: BTreeSet<_> = self.services.values().filter_map(Service::peer).collect();
        for peer in &peers {
            ensure!(
                self.services
                    .get(*peer)
                    .is_some_and(|svc| svc.peer().is_none()),
                "unknown or nested network service {peer}"
            );
        }
        self.builds.check(self.services.keys(), notes)?;
        ensure!(!self.services.is_empty(), "no active service");
        ensure!(
            self.services.len() <= 256,
            "at most 256 services are supported"
        );
        let context = Inputs {
            dir: &loaded.dir,
            project: self,
            volumes: &volumes,
            peers: &peers,
            notes,
            environments,
        };
        let mut steps: Vec<Step> = Vec::new();
        for name in order(&self.services)? {
            let mut step = self
                .step(name, loaded, &context, &steps)
                .with_context(|| format!("service {name}"))?;
            for mount in &mut step.job.mounts {
                if let Some(name) = mount.volume_name().filter(|_| !mount.anonymous()) {
                    let stored = external.get(name).context("undeclared named volume")?;
                    if stored.0 {
                        mount.require_existing();
                    } else {
                        *mount = mount.clone().with_declared(&stored.1)?;
                    }
                }
            }
            steps.push(step);
        }
        network::validate(steps.iter().map(|s| &s.job.network))?;
        Ok(steps)
    }

    fn step(
        &self,
        name: &str,
        loaded: &Loaded,
        context: &Inputs,
        earlier: &[Step],
    ) -> Result<Step> {
        let service = &self.services[name];
        // Steps are topologically ordered, so every dependency is compiled.
        let find = |peer: &String| earlier.iter().find(|step| step.name == *peer);
        let healthy = service.requiring("service_healthy");
        for peer in &healthy {
            ensure!(
                find(peer).is_some_and(|step| !step.health.off()),
                "waiting for {peer} to be healthy requires a healthcheck on it"
            );
        }
        let completed = service.requiring("service_completed_successfully");
        for peer in &completed {
            ensure!(
                find(peer).is_some_and(|step| !step.restart.restarts_success()),
                "cannot wait for completion of continuously restarting {peer}"
            );
        }
        let health = service
            .healthcheck
            .as_ref()
            .map(|config| whole_milliseconds(config)?.declare(|text| Ok(text.to_owned())))
            .transpose()
            .context("healthcheck")?
            .unwrap_or_default();
        signals::stop(service.stop_signal.as_deref(), None)?;
        let stop_grace = service
            .stop_grace_period
            .as_deref()
            .map(units::duration)
            .transpose()?
            .unwrap_or(supervisor::DEFAULT_GRACE);
        ensure!(
            stop_grace <= supervisor::MAX_GRACE,
            "stop_grace_period must not exceed 600 seconds"
        );
        let restart = service
            .restart
            .as_deref()
            .map(str::parse::<supervisor::Restart>)
            .transpose()?
            .unwrap_or_default();
        let image = service.image(&loaded.name, name);
        image::name::validate(&image)?;
        let Job { job, create } = service.job(name, context)?;
        Ok(Step {
            name: name.to_owned(),
            image,
            job,
            healthy,
            completed,
            health,
            stop_signal: service.stop_signal.clone(),
            stop_grace,
            restart,
            create,
        })
    }
}

type Volumes<'a> = (
    BTreeMap<&'a str, String>,
    BTreeMap<String, (bool, mounts::Declared)>,
);

/// Older versions named project volumes after a hash of the
/// Compose file path. Keep using such a volume instead of starting empty.
pub(super) struct Legacy {
    pub volumes: PathBuf,
    pub prefix: Option<String>,
    /// A volume of an earlier version is in use.
    pub used: Cell<bool>,
}

impl Legacy {
    fn volume(&self, key: &str, name: String) -> String {
        let Some(prefix) = &self.prefix else {
            return name;
        };
        let old = format!("{prefix}_{key}");
        let exists = |name: &str| self.volumes.join(name).symlink_metadata().is_ok();
        if !exists(&name) && exists(&old) {
            self.used.set(true);
            old
        } else {
            name
        }
    }
}

/// The health module takes whole units. Docker treats zero as the default.
fn whole_milliseconds(config: &health::Config) -> Result<health::Config> {
    let convert = |text: &Option<String>| -> Result<Option<String>> {
        let Some(text) = text else { return Ok(None) };
        let time = units::duration(text)?;
        if time.is_zero() {
            return Ok(None);
        }
        Ok(Some(format!("{}ms", time.as_millis().max(1))))
    };
    let test = config.test.as_ref().map(|test| match test {
        health::Test::Shell(script) => health::Test::Shell(script.clone()),
        health::Test::List(words) => health::Test::List(words.clone()),
    });
    let disabled =
        config.disable || matches!(&test, Some(health::Test::List(words)) if words == &["NONE"]);
    if disabled {
        return Ok(health::Config {
            disable: true,
            ..Default::default()
        });
    }
    Ok(health::Config {
        test,
        disable: false,
        interval: convert(&config.interval)?,
        timeout: convert(&config.timeout)?,
        retries: config.retries.filter(|n| *n > 0),
        start_period: convert(&config.start_period)?,
        start_interval: convert(&config.start_interval)?,
    })
}

/// Kahn's algorithm with lexical tie-breaking.
pub(super) fn order(services: &BTreeMap<String, Service>) -> Result<Vec<&str>> {
    let mut pending: BTreeMap<&str, BTreeSet<&str>> = services
        .iter()
        .map(|(name, service)| {
            let waits = service.depends_on.keys().map(String::as_str).collect();
            (name.as_str(), waits)
        })
        .collect();
    let mut out = Vec::new();
    while !pending.is_empty() {
        let name = *pending
            .iter()
            .find(|(_, waits)| waits.is_empty())
            .context("dependency cycle in the Compose file")?
            .0;
        pending.remove(name);
        for waits in pending.values_mut() {
            waits.remove(name);
        }
        out.push(name);
    }
    Ok(out)
}

//! Validate the entire Compose document before building or resolving images.
//! Batch jobs keep their sequential behavior. Service stacks use the supervisor.
mod env_file;

use crate::{build, health, image, job_from, mounts, network, registry, runtime, supervisor};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

const USAGE: &str = "bolt compose [-f FILE] config [--services | --images | --volumes | --quiet | -q] | build | pull | up [-d] [--build] [--wait] [--wait-timeout SECONDS] [--exit-code-from SERVICE] | ps | logs [--tail N] [SERVICE] | port SERVICE CONTAINER_PORT[/tcp] | exec [-T | -t] [-i] [-e NAME=VALUE] [-w PATH] SERVICE PROGRAM [args...] | down [-t|--timeout SECONDS]";

enum ConfigOutput {
    Services,
    Images,
    Volumes,
    Quiet,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Project {
    services: BTreeMap<String, Service>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    volumes: BTreeMap<String, Option<Volume>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    networks: BTreeMap<String, Network>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Network {
    #[serde(skip_serializing_if = "Option::is_none")]
    driver: Option<String>,
    // Never infer outbound permission from a missing field.
    internal: bool,
}

// A map is required here. Serde structs also accept positional sequences,
// which would silently treat a malformed attachment like [[a]] as aliases.
#[derive(Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum NetworkOption {
    Aliases,
}

type NetworkAttachment = BTreeMap<NetworkOption, Vec<String>>;

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum GroupId {
    Id(u32),
    Name(String),
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum PublishedPort {
    Target(u16),
    Mapping(String),
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Volume {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    external: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum ListOrMap<T> {
    List(Vec<String>),
    Map(BTreeMap<String, T>),
}

impl<T> Default for ListOrMap<T> {
    fn default() -> Self {
        Self::List(Vec::new())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Dependency {
    condition: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Service {
    image: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    build: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    volumes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ports: Vec<PublishedPort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entrypoint: Option<Vec<String>>,
    #[serde(default)]
    depends_on: ListOrMap<Dependency>,
    #[serde(skip_serializing_if = "Option::is_none")]
    healthcheck: Option<health::Config>,
    #[serde(skip_serializing_if = "Option::is_none")]
    restart: Option<String>,
    #[serde(
        default,
        deserialize_with = "env_file::entries",
        skip_serializing_if = "Vec::is_empty"
    )]
    env_file: Vec<env_file::Entry>,
    #[serde(default)]
    environment: ListOrMap<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    working_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    group_add: Vec<GroupId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    cap_add: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    cap_drop: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    security_opt: Vec<String>,
    #[serde(default)]
    privileged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    mem_limit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cpus: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pids_limit: Option<u64>,
    #[serde(default)]
    read_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    network_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    networks: Option<ListOrMap<Option<NetworkAttachment>>>,
}

// Never substitute environment variables from the client. Compose's $$
// escape passes a literal dollar through to the program inside the container.
fn literal(value: &str) -> Result<String> {
    ensure!(!value.contains('\0'), "NUL in Compose value");
    let mut result = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '$' {
            ensure!(
                chars.next() == Some('$'),
                "host interpolation is unsupported. Use $$ for a literal dollar"
            );
        }
        result.push(c);
    }
    Ok(result)
}

fn arguments(field: &str, values: &[String]) -> Result<Vec<OsString>> {
    ensure!(
        values.first().is_none_or(|value| !value.is_empty()),
        "{field} must start with a nonempty string"
    );
    values
        .iter()
        .map(|value| literal(value).map(OsString::from))
        .collect()
}

impl Service {
    fn dependencies(&self) -> Result<BTreeSet<&str>> {
        let mut deps = BTreeSet::new();
        match &self.depends_on {
            ListOrMap::List(names) => {
                for name in names {
                    ensure!(deps.insert(name.as_str()), "duplicate dependency {name}");
                }
            }
            ListOrMap::Map(records) => {
                for (name, dep) in records {
                    ensure!(
                        matches!(dep.condition.as_str(), "service_completed_successfully" | "service_started" | "service_healthy"),
                        "dependency {name} must use service_started, service_healthy or service_completed_successfully"
                    );
                    deps.insert(name.as_str());
                }
            }
        }
        if let Some(peer) = self.peer() {
            deps.insert(peer);
        }
        Ok(deps)
    }

    fn requiring(&self, condition: &str) -> Vec<&str> {
        match &self.depends_on {
            ListOrMap::List(_) => Vec::new(),
            ListOrMap::Map(deps) => deps
                .iter()
                .filter(|(_, dep)| dep.condition == condition)
                .map(|(name, _)| name.as_str())
                .collect(),
        }
    }

    fn peer(&self) -> Option<&str> {
        self.network_mode.as_deref()?.strip_prefix("service:")
    }

    fn network<'a>(&'a self, project: &Project) -> Result<(Option<&'a str>, &'a [String])> {
        if let Some(mode) = self.network_mode.as_deref() {
            ensure!(
                self.networks.is_none(),
                "cannot combine network_mode and networks"
            );
            ensure!(
                project.networks.is_empty() || !matches!(mode, "bridge" | "slirp"),
                "use networks to join the declared project bridge"
            );
            return Ok((Some(mode), &[]));
        }
        let (name, aliases): (&str, &[String]) = match &self.networks {
            Some(ListOrMap::List(names)) if names.len() == 1 => (&names[0], &[]),
            Some(ListOrMap::Map(entries)) if entries.len() == 1 => {
                let (name, attachment) = entries.first_key_value().unwrap();
                let aliases = attachment
                    .as_ref()
                    .and_then(|a| a.get(&NetworkOption::Aliases))
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                (name, aliases)
            }
            Some(_) => anyhow::bail!("expected one project network"),
            None => ("default", &[]),
        };
        let network = project.networks.get(name);
        ensure!(
            self.networks.is_none() || network.is_some(),
            "undeclared network {name}"
        );
        Ok((
            network.map(|n| if n.internal { "bridge" } else { "slirp" }),
            aliases,
        ))
    }

    fn job(
        &self,
        project: &Project,
        name: &str,
        dir: &Path,
        volume_names: &BTreeMap<&str, String>,
        shared: bool,
        env_budget: &mut usize,
    ) -> Result<runtime::Job> {
        image::validate_tag(&self.image)?;
        if let Some(context) = &self.build {
            ensure!(
                !context.is_empty() && !context.contains(['$', '\0']) && !context.contains("://"),
                "expected a local build context"
            );
        }
        let command = self.command.as_deref().unwrap_or_default();
        ensure!(
            !self.entrypoint.as_ref().is_some_and(Vec::is_empty) || !command.is_empty(),
            "clearing entrypoint requires a command"
        );
        let mut args = Vec::<OsString>::new();
        if self.peer().is_some() {
            ensure!(self.ports.is_empty(), "publish ports on the network owner");
        }
        let (mode, aliases) = self.network(project)?;
        if shared || self.peer().is_some() {
            ensure!(
                !shared || matches!(mode, None | Some("loopback")),
                "service: sharing requires a private loopback owner"
            );
            args.push("--network=loopback".into());
        } else if let Some(mode) = mode {
            args.push(format!("--network={mode}").into());
        }
        for port in &self.ports {
            let spec = match port {
                PublishedPort::Target(n) => n.to_string().into(),
                PublishedPort::Mapping(value) => value.into(),
            };
            args.extend(["--publish".into(), spec]);
        }
        for spec in &self.volumes {
            let spec = literal(spec)?;
            let (src, dest) = spec
                .split_once(':')
                .context("expected source:/target[:ro|rw]")?;
            let source = if src.starts_with('/') {
                src.to_owned()
            } else if src == "." || src.starts_with("./") {
                let rel = src.strip_prefix("./").unwrap_or("");
                let path = if rel.is_empty() {
                    dir.to_path_buf()
                } else {
                    dir.join(rel)
                };
                let raw = path.to_str().context("non-UTF-8 bind path")?;
                ensure!(!raw.contains(':'), "colon in bind path");
                raw.to_owned()
            } else {
                volume_names
                    .get(src)
                    .context("undeclared named volume")?
                    .clone()
            };
            args.extend(["-v".into(), format!("{source}:{dest}").into()]);
        }
        if self.read_only {
            args.push("--read-only".into());
        }
        for (flag, field) in [
            ("-w", &self.working_dir),
            ("--hostname", &self.hostname),
            ("--user", &self.user),
        ] {
            if let Some(value) = field {
                args.extend([flag.into(), literal(value)?.into()]);
            }
        }
        if self.privileged {
            args.push("--privileged".into());
        }
        for (flag, values) in [("--cap-add", &self.cap_add), ("--cap-drop", &self.cap_drop)] {
            for value in values {
                args.extend([flag.into(), literal(value)?.into()]);
            }
        }
        for option in &self.security_opt {
            let option = runtime::seccomp::relative_to(dir, &literal(option)?);
            args.extend(["--security-opt".into(), option]);
        }
        for group in &self.group_add {
            let group = match group {
                GroupId::Id(id) => id.to_string(),
                GroupId::Name(name) => literal(name)?,
            };
            args.extend(["--group-add".into(), group.into()]);
        }
        let mut from_files = env_file::load(dir, &self.env_file, env_budget)?;
        let mut names = BTreeSet::new();
        let mut add_env = |key: &str, value: &str| -> Result<()> {
            ensure!(
                !key.is_empty() && !key.contains(['=', '$', '\0']),
                "invalid environment name"
            );
            ensure!(names.insert(key.to_owned()), "duplicate variable {key}");
            from_files.remove(key);
            args.extend(["-e".into(), format!("{key}={}", literal(value)?).into()]);
            Ok(())
        };
        match &self.environment {
            ListOrMap::List(pairs) => {
                for pair in pairs {
                    let (key, value) = pair
                        .split_once('=')
                        .context("expected explicit NAME=VALUE")?;
                    add_env(key, value)?;
                }
            }
            ListOrMap::Map(map) => {
                for (key, value) in map {
                    add_env(key, value)?;
                }
            }
        }
        for (key, value) in from_files {
            args.extend(["-e".into(), format!("{key}={value}").into()]);
        }
        args.push(self.image.clone().into());
        args.extend(arguments("command", command)?);
        let mut job = job_from(args)?.1;
        job.network.service_names(name, aliases)?;
        job.entrypoint = self
            .entrypoint
            .as_deref()
            .map(|values| arguments("entrypoint", values))
            .transpose()?;
        job.clear_cmd =
            job.entrypoint.is_some() || self.command.as_ref().is_some_and(Vec::is_empty);
        job.limits.cpus = self.cpus;
        job.limits.pids = self.pids_limit;
        if let Some(memory) = &self.mem_limit {
            let (number, scale) = memory
                .strip_suffix(['m', 'M'])
                .map(|n| (n, 1))
                .or_else(|| memory.strip_suffix(['g', 'G']).map(|n| (n, 1024)))
                .context("mem_limit must use whole MiB or GiB, e.g. 64m or 1g")?;
            job.limits.memory_mb = Some(
                number
                    .parse::<u64>()?
                    .checked_mul(scale)
                    .context("mem_limit too large")?,
            );
        }
        job.limits.settings()?;
        Ok(job)
    }
}

struct Step<'a> {
    name: &'a str,
    image: &'a str,
    job: runtime::Job,
    healthy: Vec<&'a str>,
    completed: Vec<&'a str>,
    health: Option<health::Check>,
    restart: supervisor::Restart,
}

impl Project {
    fn plan(&self, dir: &Path, prefix: &str) -> Result<Vec<Step<'_>>> {
        ensure!(
            self.networks.len() <= 1,
            "only one project network is supported"
        );
        for (name, definition) in &self.networks {
            mounts::validate_name(name)?;
            ensure!(
                matches!(definition.driver.as_deref(), None | Some("bridge")),
                "only the bridge driver is supported"
            );
        }
        let mut volume_names = BTreeMap::new();
        let mut external = BTreeMap::new();
        let default = Volume::default();
        for (key, definition) in &self.volumes {
            mounts::validate_name(key)?;
            let definition = definition.as_ref().unwrap_or(&default);
            let actual = match &definition.name {
                Some(name) => {
                    mounts::validate_name(name)?;
                    name.clone()
                }
                None if definition.external => key.clone(),
                None => format!("{prefix}_{key}"),
            };
            // A second alias must not be allowed to create an external
            // volume before the service that requires its existing data.
            ensure!(
                external
                    .insert(actual.clone(), definition.external)
                    .is_none_or(|policy| policy == definition.external),
                "volume {actual:?} cannot be both external and project-managed"
            );
            volume_names.insert(key.as_str(), actual);
        }
        let peers: BTreeSet<_> = self.services.values().filter_map(Service::peer).collect();
        for peer in &peers {
            ensure!(
                self.services
                    .get(*peer)
                    .is_some_and(|svc| svc.peer().is_none()),
                "unknown or nested network service {peer}"
            );
        }
        let mut built = BTreeSet::new();
        for service in self.services.values().filter(|s| s.build.is_some()) {
            ensure!(
                built.insert(&service.image),
                "multiple builds for the same image"
            );
        }
        ensure!(
            (1..=256).contains(&self.services.len()),
            "expected 1 to 256 services"
        );
        let mut pending = BTreeMap::new();
        for (name, svc) in &self.services {
            ensure!(
                name.len() <= 128
                    && name
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphanumeric)
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)),
                "invalid service name {name:?}"
            );
            let deps = svc
                .dependencies()
                .with_context(|| format!("service {name}"))?;
            for dependency in &deps {
                ensure!(
                    self.services.contains_key(*dependency),
                    "service {name} depends on unknown service {dependency}"
                );
            }
            pending.insert(name.as_str(), deps);
        }
        // Kahn's algorithm, with lexical tie-breaking and bounded graph size.
        let mut steps = Vec::new();
        let mut env_budget = env_file::PROJECT_BYTES;
        let mut monitored = BTreeSet::new();
        let mut continuous = BTreeSet::new();
        while !pending.is_empty() {
            let (&name, _) = pending
                .iter()
                .find(|(_, deps)| deps.is_empty())
                .context("dependency cycle in compose file")?;
            pending.remove(name);
            for deps in pending.values_mut() {
                deps.remove(name);
            }
            let svc = &self.services[name];
            // The plan is topologically ordered. Validate each dependency
            // against its compiled policy, including disabled health checks.
            let healthy = svc.requiring("service_healthy");
            for &dependency in &healthy {
                ensure!(
                    monitored.contains(dependency),
                    "service {name} requires a health check on {dependency}"
                );
            }
            let completed = svc.requiring("service_completed_successfully");
            for &dependency in &completed {
                ensure!(
                    !continuous.contains(dependency),
                    "service {name} cannot wait for completion of continuously restarting {dependency}"
                );
            }
            let health = svc
                .healthcheck
                .as_ref()
                .map(|config| config.compile(literal))
                .transpose()
                .with_context(|| format!("health check for service {name}"))?
                .flatten();
            let restart = svc
                .restart
                .as_deref()
                .map(str::parse::<supervisor::Restart>)
                .transpose()
                .with_context(|| format!("restart policy for service {name}"))?
                .unwrap_or_default();
            if health.is_some() {
                monitored.insert(name);
            }
            if restart.restarts_success() {
                continuous.insert(name);
            }
            let mut job = svc
                .job(
                    self,
                    name,
                    dir,
                    &volume_names,
                    peers.contains(name),
                    &mut env_budget,
                )
                .with_context(|| format!("service {name}"))?;
            for mount in &mut job.mounts {
                if let Some(name) = mount.volume_name() {
                    if *external.get(name).context("undeclared named volume")? {
                        mount.require_existing();
                    }
                }
            }
            steps.push(Step {
                name,
                image: &svc.image,
                job,
                healthy,
                completed,
                health,
                restart,
            });
        }
        network::validate(steps.iter().map(|s| &s.job.network))?;
        Ok(steps)
    }
}

fn wait_timeout(seconds: &str) -> Result<Duration> {
    let valid = "expected --wait-timeout in whole seconds from 1 to 3600";
    ensure!(seconds.bytes().all(|b| b.is_ascii_digit()), valid);
    let seconds: u64 = seconds.parse().context(valid)?;
    ensure!((1..=3600).contains(&seconds), valid);
    Ok(Duration::from_secs(seconds))
}

pub fn execute(base: &Path, args: Vec<OsString>) -> Result<i32> {
    if matches!(args.as_slice(), [flag] if flag == "--help" || flag == "-h") {
        println!("{USAGE}\nRun finite jobs or supervise a private service stack.");
        println!("Use up --wait to detach once services are ready. --wait-timeout sets the limit in seconds (default 120, maximum 3600) and implies --wait.");
        return Ok(0);
    }
    let mut args = args.into_iter().peekable();
    let file = if matches!(args.peek().and_then(|s| s.to_str()), Some("-f" | "--file")) {
        args.next();
        PathBuf::from(args.next().context(USAGE)?)
    } else {
        [
            "compose.yaml",
            "compose.yml",
            "docker-compose.yaml",
            "docker-compose.yml",
        ]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
        .context("no Compose file in this directory. Specify -f FILE")?
    };
    let file = fs_path(&file)?;
    let dir = file.parent().context("missing project directory")?;
    let key = supervisor::project_key(&file);
    let action = args
        .next()
        .and_then(|a| a.into_string().ok())
        .context(USAGE)?;
    if action == "exec" {
        // Only the existing project socket identifies the target. The file
        // may have changed since startup, so never rebuild or reload it here.
        return crate::exec::execute(base, Some(&key), args.collect());
    }
    if action == "port" {
        return supervisor::port(base, Some(&key), args);
    }
    if action == "logs" {
        return supervisor::compose_logs(base, &key, args);
    }
    if action == "down" {
        let grace = supervisor::stop_timeout(&mut args)?;
        ensure!(args.next().is_none(), USAGE);
        return supervisor::stop(base, &key, grace);
    }
    let mut config_output = None;
    let mut detached = false;
    let mut wait = false;
    let mut timeout = None;
    let mut rebuild = false;
    let mut exit_from = None;
    while let Some(arg) = args.next() {
        match (action.as_str(), arg.to_str()) {
            ("config", Some(flag)) if config_output.is_none() => {
                config_output = Some(match flag {
                    "--services" => ConfigOutput::Services,
                    "--images" => ConfigOutput::Images,
                    "--volumes" => ConfigOutput::Volumes,
                    "--quiet" | "-q" => ConfigOutput::Quiet,
                    _ => anyhow::bail!(USAGE),
                });
            }
            ("up", Some("-d" | "--detach")) if !detached => detached = true,
            ("up", Some("--build")) if !rebuild => rebuild = true,
            ("up", Some("--wait")) if !wait => wait = true,
            ("up", Some(key))
                if timeout.is_none()
                    && (key == "--wait-timeout" || key.starts_with("--wait-timeout=")) =>
            {
                let seconds = match key.strip_prefix("--wait-timeout=") {
                    Some(s) => s.to_owned(),
                    None => args
                        .next()
                        .and_then(|s| s.into_string().ok())
                        .context(USAGE)?,
                };
                timeout = Some(wait_timeout(&seconds)?);
            }
            ("up", Some("--exit-code-from")) if exit_from.is_none() => {
                exit_from = Some(
                    args.next()
                        .and_then(|a| a.into_string().ok())
                        .context(USAGE)?,
                );
            }
            _ => anyhow::bail!(USAGE),
        }
    }
    let wait = timeout.or_else(|| wait.then(|| Duration::from_secs(120)));
    detached |= wait.is_some();
    ensure!(
        !detached || exit_from.is_none(),
        "--exit-code-from requires foreground mode"
    );
    if action == "ps" {
        return supervisor::request(base, &key, &action, None);
    }
    ensure!(
        matches!(action.as_str(), "config" | "pull" | "build" | "up"),
        USAGE
    );
    let mut text = String::new();
    File::open(&file)
        .with_context(|| format!("opening {}", file.display()))?
        .take(1_048_577)
        .read_to_string(&mut text)
        .with_context(|| format!("reading {}", file.display()))?;
    ensure!(text.len() <= 1_048_576, "Compose file exceeds 1 MiB");
    // Deserialize through Value so YAML duplicate mapping keys are errors
    // before deserializing into BTreeMaps, which would silently replace them.
    let yaml: yaml_serde::Value = yaml_serde::from_str(&text).context("invalid Compose YAML")?;
    // Serde also accepts positional sequences for structs. A volume
    // declaration must never infer an ownership policy from such a list.
    if let Some(volumes) = yaml.get("volumes").and_then(yaml_serde::Value::as_mapping) {
        ensure!(
            volumes.values().all(|v| v.is_null() || v.is_mapping()),
            "expected a volume definition map or an empty declaration"
        );
    }
    let project: Project = yaml_serde::from_value(yaml).context("unsupported Compose structure")?;
    let mut steps = project.plan(dir, &key)?;
    if let Some(name) = &exit_from {
        ensure!(
            project.services.contains_key(name),
            "unknown exit service {name}"
        );
    }
    if action == "config" {
        match config_output {
            None => print!("{}", yaml_serde::to_string(&project)?),
            Some(ConfigOutput::Quiet) => (),
            Some(ConfigOutput::Services) => {
                for step in steps {
                    println!("{}", step.name);
                }
            }
            Some(ConfigOutput::Images) => {
                for step in steps {
                    println!("{}", step.image);
                }
            }
            Some(ConfigOutput::Volumes) => {
                for name in project.volumes.keys() {
                    println!("{name}");
                }
            }
        }
        return Ok(0);
    }

    // Fail before any build or launch, even if only the final service
    // references a missing external volume. The foreground process keeps
    // these leases through batch completion or detached startup.
    let external_leases = if action == "up" {
        mounts::hold_external(base, steps.iter().flat_map(|s| &s.job.mounts))?
    } else {
        Vec::new()
    };

    if action == "build" || action == "up" {
        for step in &steps {
            if let Some(context) = &project.services[step.name].build {
                if action == "build"
                    || rebuild
                    || !base.join("tags").join(step.image).try_exists()?
                {
                    build::execute(
                        base,
                        vec![
                            "-t".into(),
                            step.image.into(),
                            dir.join(context).into_os_string(),
                        ],
                    )?;
                }
            }
        }
        if action == "build" {
            return Ok(0);
        }
    }
    let mut images = BTreeMap::new();
    for step in &steps {
        if let std::collections::btree_map::Entry::Vacant(entry) = images.entry(step.image) {
            entry.insert(
                registry::resolve(base, step.image).with_context(|| {
                    format!("resolving {} for service {}", step.image, step.name)
                })?,
            );
            if action == "pull" {
                println!("{} ready", step.image);
            }
        }
    }
    if action == "up" {
        // A missing executable in a later service must fail before the first
        // job can run, even in a sequential batch.
        for step in &mut steps {
            images[step.image]
                .apply(&mut step.job, false)
                .with_context(|| format!("service {}", step.name))?;
        }
        let concurrent = project
            .services
            .values()
            .any(|service| match &service.depends_on {
                ListOrMap::Map(map) => map.values().any(|dep| dep.condition == "service_started"),
                ListOrMap::List(_) => false,
            });
        let services = detached
            || exit_from.is_some()
            || concurrent
            || steps.iter().any(|s| {
                s.job.network.enabled()
                    || s.health.is_some()
                    || s.restart != supervisor::Restart::Never
            });
        if services {
            let mut tasks = Vec::new();
            for s in steps {
                let started = project.services[s.name]
                    .dependencies()?
                    .into_iter()
                    .collect();
                tasks.push(supervisor::Task {
                    name: s.name,
                    identity: None,
                    image: images[s.image].root.clone(),
                    job: s.job,
                    completed: s.completed,
                    started,
                    healthy: s.healthy,
                    health: s.health,
                    restart: s.restart,
                });
            }
            return supervisor::start(
                base,
                &key,
                tasks,
                detached,
                exit_from.as_deref(),
                wait,
                external_leases,
            );
        }
        for step in steps {
            eprintln!("bolt: starting {}", step.name);
            let code = runtime::run(&images[step.image], step.job)
                .with_context(|| format!("running {}", step.name))?;
            if code != 0 {
                eprintln!("bolt: {} exited with {code}", step.name);
                return Ok(code);
            }
        }
    }
    Ok(0)
}

fn fs_path(file: &Path) -> Result<PathBuf> {
    // A stable absolute project path makes control commands independent of cwd.
    let name = file.file_name().context("missing Compose filename")?;
    let dir = std::path::absolute(file)?
        .parent()
        .context("missing project directory")?
        .canonicalize()?;
    Ok(dir.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_deadlines_use_bounded_whole_seconds() {
        for (arg, seconds) in [("1", 1), ("120", 120), ("3600", 3600)] {
            assert_eq!(wait_timeout(arg).unwrap(), Duration::from_secs(seconds));
        }
        for arg in [
            "",
            "0",
            "-1",
            "+4",
            "1.5",
            "50ms",
            "3601",
            "18446744073709551616",
        ] {
            assert!(wait_timeout(arg).is_err(), "{arg}");
        }
    }

    #[test]
    fn completion_dependencies_require_a_terminal_success() {
        let plan = |policy: &str| -> Result<()> {
            let yaml = format!(
                "services:\n  init: {{image: demo, restart: '{policy}'}}\n  app:\n    image: demo\n    depends_on:\n      init: {{condition: service_completed_successfully}}"
            );
            let project: Project = yaml_serde::from_str(&yaml)?;
            project.plan(Path::new("."), "project")?;
            Ok(())
        };
        for policy in ["always", "unless-stopped"] {
            assert!(plan(policy).is_err(), "{policy}");
        }
        for policy in ["no", "on-failure", "on-failure:2"] {
            plan(policy).unwrap();
        }
    }
}

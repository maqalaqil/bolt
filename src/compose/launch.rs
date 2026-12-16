//! `up`, `create` and `scale`: from a loaded file to the engine.
use super::{
    commands::{parallel, say, seconds, Target},
    container::{Names, Stored},
    dotenv::{self, Variables},
    engine::{encode, status, Engine},
    images::Images,
    load::{self, Loaded, Source},
    output::{self, Wanted},
    plan::{Environments, Legacy, Project},
    state::{self, Container, HASH, PROJECT},
    template::Missing,
    units, up,
};
use crate::{
    cli::args::{Args, Opt},
    runtime::seccomp,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc,
    },
    thread,
    time::Duration,
};
use yaml_serde::{Mapping, Value};

static SIGNALS: AtomicUsize = AtomicUsize::new(0);

extern "C" fn interrupt(_: libc::c_int) {
    SIGNALS.fetch_add(1, Ordering::Relaxed);
}

const SCALE: &str = "usage: bolt compose scale [--no-deps] SERVICE=N [SERVICE=N...]";

/// The services that a command names. They need no active profile.
pub(super) fn named(action: &str, args: &[String]) -> Result<Vec<String>> {
    let args = args.to_vec();
    Ok(match action {
        "pull" => super::images::pull_options(args)?
            .names(0, usize::MAX)?
            .to_vec(),
        "run" => super::once::run_options(args)?.names(1, usize::MAX)?[..1].to_vec(),
        "scale" => {
            let args = Args::parse(args, SCALE, &[Opt::flag("--no-deps", None)])?;
            let names = args.names(1, usize::MAX)?.iter();
            names
                .filter_map(|arg| Some(arg.split_once('=')?.0.to_owned()))
                .collect()
        }
        "push" => super::publish::push_options(args)?
            .names(0, usize::MAX)?
            .to_vec(),
        "build" => super::publish::build_options(args)?
            .names(0, usize::MAX)?
            .to_vec(),
        "watch" => super::watch::parse(args)?.names(0, usize::MAX)?.to_vec(),
        _ => Args::parse(args, UP, &up_options())?
            .names(0, usize::MAX)?
            .to_vec(),
    })
}

/// A project that was read completely, ready for the engine.
pub(super) struct Launch<'a> {
    pub base: &'a Path,
    pub source: &'a Source,
    pub loaded: &'a Loaded,
    pub project: &'a Project,
    pub environments: &'a Environments,
    pub target: &'a Target<'a>,
    pub legacy: &'a Legacy,
}

/// Engine names and stored files of the project.
#[derive(Default)]
struct Resources {
    networks: BTreeMap<String, String>,
    volumes: BTreeMap<String, String>,
    files: BTreeMap<(&'static str, String), Stored>,
}

fn section<'a>(root: &'a Mapping, name: &str) -> impl Iterator<Item = (&'a str, &'a Mapping)> {
    let entries = root.get(name).and_then(Value::as_mapping);
    entries
        .into_iter()
        .flatten()
        .filter_map(|(key, entry)| Some((key.as_str()?, entry.as_mapping()?)))
}

fn flag(entry: &Mapping, name: &str) -> bool {
    entry.get(name).and_then(Value::as_bool).unwrap_or(false)
}

const UP: &str = "usage: bolt compose up [-d] [--build | --no-build] [--wait] [--wait-timeout SECONDS] [--force-recreate | --no-recreate] [--no-start] [--no-deps] [--remove-orphans] [--scale SERVICE=N]... [--pull POLICY] [-V] [-t SECONDS] [--abort-on-container-exit] [--exit-code-from SERVICE] [--attach SERVICE]... [--no-attach SERVICE]... [--no-color] [--no-log-prefix] [--timestamps] [SERVICE...]";

fn up_options() -> Vec<Opt> {
    vec![
        Opt::flag("--detach", Some("-d")),
        Opt::flag("--build", None),
        Opt::flag("--no-build", None),
        Opt::flag("--wait", None),
        Opt::flag("--force-recreate", None),
        Opt::flag("--no-recreate", None),
        Opt::flag("--no-start", None),
        Opt::flag("--no-deps", None),
        Opt::flag("--remove-orphans", None),
        Opt::flag("--quiet-pull", None),
        Opt::flag("--renew-anon-volumes", Some("-V")),
        Opt::flag("--abort-on-container-exit", None),
        Opt::flag("--abort-on-container-failure", None),
        Opt::flag("--no-color", None),
        Opt::flag("--no-log-prefix", None),
        Opt::flag("--timestamps", None),
        Opt::flag("--yes", Some("-y")),
        Opt::value("--wait-timeout", None),
        Opt::value("--scale", None),
        Opt::value("--pull", None),
        Opt::value("--timeout", Some("-t")),
        Opt::value("--exit-code-from", None),
        Opt::value("--attach", None),
        Opt::value("--no-attach", None),
    ]
}

impl Launch<'_> {
    /// The named services with everything they depend on.
    pub fn selection(&self, names: &[String], alone: bool) -> Result<BTreeSet<&str>> {
        let services = &self.project.services;
        let mut open: Vec<&str> = Vec::new();
        for name in names {
            let (name, _) = services
                .get_key_value(name)
                .with_context(|| format!("no such service: {name}"))?;
            open.push(name);
        }
        if names.is_empty() {
            open.extend(services.keys().map(String::as_str));
        }
        let mut out = BTreeSet::new();
        while let Some(name) = open.pop() {
            if out.insert(name) && !alone {
                open.extend(services[name].depends_on.keys().map(String::as_str));
            }
        }
        Ok(out)
    }

    fn definition(&self, root: &Mapping, name: &str) -> Result<Mapping> {
        let service = root
            .get("services")
            .and_then(|services| services.get(name))
            .and_then(Value::as_mapping)
            .with_context(|| format!("no such service: {name}"))?;
        let mut service = service.clone();
        // The engine never opens files for its clients.
        if let Some(options) = service.get_mut("security_opt") {
            for option in options.as_sequence_mut().into_iter().flatten() {
                let text = option.as_str().unwrap_or_default();
                let text = seccomp::relative_to(&self.source.dir, text);
                let text = text.to_str().context("security_opt must be UTF-8")?;
                *option = seccomp::load(text)?.into();
            }
        }
        let files = service.remove("label_file");
        let files: Vec<PathBuf> = match &files {
            Some(Value::String(path)) => vec![path.into()],
            Some(Value::Sequence(paths)) => paths
                .iter()
                .filter_map(|path| path.as_str().map(PathBuf::from))
                .collect(),
            _ => Vec::new(),
        };
        let mut labels = Variables::new();
        let mut budget = dotenv::FILE_BYTES;
        for file in files {
            let missing = Missing::default();
            dotenv::load(
                &file,
                true,
                false,
                &mut labels,
                &mut budget,
                &|name| self.source.lookup(name),
                &missing,
            )?;
        }
        if !labels.is_empty() {
            let own = load::entries(&mut service, "labels");
            for (name, value) in labels {
                if !own.contains_key(name.as_str()) {
                    own.insert(name.into(), value.into());
                }
            }
        }
        Ok(service)
    }

    /// Create missing networks and volumes and look up external ones.
    fn resources(
        &self,
        engine: &mut Engine,
        root: &Mapping,
        existing: &mut Vec<Container>,
    ) -> Result<Resources> {
        let mut out = Resources::default();
        for (kind, entries) in [
            ("networks", self.networks(root)),
            (
                "volumes",
                section(root, "volumes")
                    .map(|(k, v)| (k.to_owned(), v.clone()))
                    .collect(),
            ),
        ] {
            let owned = if entries.values().any(|entry| !flag(entry, "external")) {
                state::owned(engine, kind, &self.loaded.name)?
            } else {
                BTreeMap::new()
            };
            for (key, entry) in &entries {
                let fallback = format!("{}_{key}", self.loaded.name);
                // Reading the file fills in the usual name.
                let named = load::text(entry, "name").filter(|name| *name != fallback);
                let named = named.map(str::to_owned);
                let name = match named {
                    Some(name) => name,
                    None if kind == "volumes" && !flag(entry, "external") => {
                        let name = self.legacy.volume(key, fallback.clone());
                        if name != fallback {
                            // An earlier version made it, without labels.
                            out.volumes.insert(key.clone(), name);
                            continue;
                        }
                        name
                    }
                    None => fallback,
                };
                let noun = &kind[..kind.len() - 1];
                if flag(entry, "external") {
                    ensure!(
                        state::exists(engine, kind, &name)?,
                        "external {noun} {name:?} does not exist. Create it first"
                    );
                } else {
                    let mut body = state::resource(kind, &self.loaded.name, key, entry);
                    body["Name"] = name.clone().into();
                    let hash = format!("{:x}", Sha256::digest(body.to_string()));
                    body["Labels"][HASH] = hash.clone().into();
                    match owned.get(&name) {
                        Some(old) if *old == hash || old.is_empty() => (),
                        Some(_) if kind == "volumes" => eprintln!(
                            "bolt: warning: volume {name} exists with other settings. Remove it to apply the new ones"
                        ),
                        Some(_) => {
                            self.replace_network(engine, &name, existing)?;
                            state::create(engine, kind, &body)?;
                        }
                        None => {
                            state::create(engine, kind, &body)
                                .with_context(|| format!("{noun} {name}"))?;
                            eprintln!(" {}{} {name}  Created", noun[..1].to_uppercase(), &noun[1..]);
                        }
                    }
                }
                let names = if kind == "networks" {
                    &mut out.networks
                } else {
                    &mut out.volumes
                };
                names.insert(key.clone(), name);
            }
        }
        for kind in ["secrets", "configs"] {
            for (key, entry) in section(root, kind) {
                out.files
                    .insert((kind, key.to_owned()), self.stored(kind, key, entry)?);
            }
        }
        Ok(out)
    }

    /// Declared networks, and the default one if a service joins it.
    fn networks(&self, root: &Mapping) -> BTreeMap<String, Mapping> {
        let mut out: BTreeMap<String, Mapping> = root
            .get("networks")
            .and_then(Value::as_mapping)
            .into_iter()
            .flatten()
            .filter_map(|(key, entry)| {
                let entry = entry.as_mapping().cloned().unwrap_or_default();
                Some((key.as_str()?.to_owned(), entry))
            })
            .collect();
        let implicit = |service: &Mapping| {
            let joined = service.get("networks").and_then(Value::as_mapping);
            !service.contains_key("network_mode") && joined.is_none_or(Mapping::is_empty)
        };
        if section(root, "services").any(|(_, service)| implicit(service)) {
            out.entry("default".into()).or_default();
        } else {
            let named = |(_, service): (&str, &Mapping)| {
                let joined = service.get("networks").and_then(Value::as_mapping);
                joined.is_some_and(|joined| joined.contains_key("default"))
            };
            if !section(root, "services").any(named) {
                out.remove("default");
            }
        }
        out
    }

    /// Changed settings need a new network, and so do its containers.
    fn replace_network(
        &self,
        engine: &mut Engine,
        name: &str,
        existing: &mut Vec<Container>,
    ) -> Result<()> {
        let uses = |c: &Container| !c.raw["NetworkSettings"]["Networks"][name].is_null();
        let members: Vec<&Container> = existing.iter().filter(|c| uses(c)).collect();
        parallel(self.base, &members, &|engine, container| {
            say(container, "Recreating");
            state::stop(engine, &container.id, None)?;
            state::remove(engine, &container.id, false)
        })?;
        existing.retain(|c| !uses(c));
        engine.call("DELETE", &format!("/networks/{}", encode(name)), None)?;
        Ok(())
    }

    fn stored(&self, kind: &str, key: &str, entry: &Mapping) -> Result<Stored> {
        if let Some(path) = load::text(entry, "file") {
            ensure!(
                Path::new(path).exists(),
                "{kind}.{key}: {path} does not exist"
            );
            return Ok(Stored::File(path.into()));
        }
        if let Some(content) = load::text(entry, "content") {
            return Ok(Stored::Content(content.into()));
        }
        if let Some(name) = load::text(entry, "environment") {
            let value = self.source.lookup(name);
            return Ok(Stored::Content(value.with_context(|| {
                format!("{kind}.{key}: variable {name} is not set")
            })?));
        }
        bail!(
            "{kind}.{key}: Bolt has no store for external {kind}. Use file, environment or content"
        )
    }

    fn replicas(&self, name: &str, scales: &BTreeMap<&str, u32>) -> Result<u32> {
        let service = self
            .loaded
            .root
            .get("services")
            .and_then(|services| services.get(name));
        let int = |value: Option<&Value>| value.and_then(Value::as_u64);
        let own = service.and_then(|s| {
            int(s.get("scale")).or_else(|| int(s.get("deploy").and_then(|d| d.get("replicas"))))
        });
        let count = match scales.get(name) {
            Some(count) => *count,
            None => u32::try_from(own.unwrap_or(1)).context("too many replicas")?,
        };
        let fixed = service.is_some_and(|s| s.get("container_name").is_some());
        ensure!(
            count < 2 || !fixed,
            "service {name}: container_name allows only one replica"
        );
        Ok(count)
    }

    /// Everything between reading the file and starting containers.
    #[allow(clippy::too_many_arguments)]
    pub fn converge(
        &self,
        engine: &mut Engine,
        services: &BTreeSet<&str>,
        images: &Images,
        scales: &BTreeMap<&str, u32>,
        choices: up::Choices,
        existing: &mut Vec<Container>,
        then: impl FnOnce(&up::Stack, BTreeMap<String, Vec<String>>) -> Result<i32>,
    ) -> Result<i32> {
        // Networks and volumes of services that stay out are not created.
        let mut root = self.loaded.root.clone();
        load::entries(&mut root, "services")
            .retain(|name, _| name.as_str().is_some_and(|name| services.contains(name)));
        let root = load::used(&root);
        let resources = self.resources(engine, &root, existing)?;
        let definitions = services
            .iter()
            .map(|name| Ok((*name, self.definition(&root, name)?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        self.create_sources(&definitions)?;
        let mut stack = BTreeMap::new();
        for (name, definition) in &definitions {
            let (image, image_id) = images.0[*name].clone();
            let grace = load::text(definition, "stop_grace_period");
            let grace = grace.map(units::duration).transpose()?;
            let service = up::Service {
                definition,
                depends_on: &self.project.services[*name].depends_on,
                image,
                image_id,
                replicas: self.replicas(name, scales)?,
                grace: grace.map(|time| time.as_secs_f64().ceil() as u32),
            };
            stack.insert(*name, service);
        }
        let files: Vec<String> = self
            .source
            .files
            .iter()
            .map(|file| file.display().to_string())
            .collect();
        let stack = up::Stack {
            base: self.base,
            names: Names {
                project: &self.loaded.name,
                networks: &resources.networks,
                volumes: &resources.volumes,
                files: &resources.files,
            },
            services: stack,
            environments: self.environments,
            labels: BTreeMap::from([
                (format!("{PROJECT}.config_files"), files.join(",")),
                (
                    format!("{PROJECT}.working_dir"),
                    self.source.dir.display().to_string(),
                ),
                (
                    "com.docker.compose.version".into(),
                    format!("bolt-{}", env!("CARGO_PKG_VERSION")),
                ),
            ]),
            choices,
        };
        let started = stack.converge(existing)?;
        then(&stack, started)
    }

    /// Docker creates missing directories of short bind mounts.
    fn create_sources(&self, definitions: &BTreeMap<&str, Mapping>) -> Result<()> {
        let mounts = definitions
            .values()
            .filter_map(|service| service.get("volumes")?.as_sequence())
            .flatten();
        for mount in mounts {
            let text = |key: &str| mount.get(key).and_then(Value::as_str);
            let create = mount
                .get("bind")
                .and_then(|bind| bind.get("create_host_path"));
            let (Some("bind"), Some(path)) = (text("type"), text("source")) else {
                continue;
            };
            let path = Path::new(path);
            if create.and_then(Value::as_bool) == Some(true) && !path.try_exists()? {
                std::fs::create_dir_all(path)
                    .with_context(|| format!("creating bind source {}", path.display()))?;
            }
        }
        Ok(())
    }

    pub fn up(&self, args: Vec<String>, create: bool) -> Result<i32> {
        let args = Args::parse(args, UP, &up_options())?;
        let names = args.names(0, usize::MAX)?;
        for (a, b) in [
            ("--build", "--no-build"),
            ("--force-recreate", "--no-recreate"),
            ("--detach", "--exit-code-from"),
            ("--wait", "--exit-code-from"),
            ("--detach", "--abort-on-container-exit"),
        ] {
            ensure!(
                !(args.has(a) && args.has(b)),
                "{a} and {b} exclude each other"
            );
        }
        let mut scales = BTreeMap::new();
        for scale in args.all("--scale") {
            let (name, count) = scale
                .split_once('=')
                .context("expected --scale SERVICE=N")?;
            ensure!(
                self.project.services.contains_key(name),
                "no such service: {name}"
            );
            scales.insert(name, count.parse().context("expected --scale SERVICE=N")?);
        }
        let exit_from = args.get("--exit-code-from");
        if let Some(name) = exit_from {
            ensure!(
                self.project.services.contains_key(name),
                "no such service: {name}"
            );
        }
        let services = self.selection(names, args.has("--no-deps"))?;
        ensure!(!services.is_empty(), "no active service");
        let mut engine = Engine::new(self.base);
        let mut existing = self.target.all(&mut engine)?;
        let rebuild = match (args.has("--build"), args.has("--no-build")) {
            (true, _) => Some(true),
            (_, true) => Some(false),
            _ => None,
        };
        let images = self.images(&mut engine, &services, rebuild, args.get("--pull"))?;
        self.handle_orphans(&mut engine, &mut existing, args.has("--remove-orphans"))?;
        let start = !create && !args.has("--no-start");
        let wait = args.has("--wait") || args.get("--wait-timeout").is_some();
        let detached = !start || wait || args.has("--detach");
        let choices = up::Choices {
            force: args.has("--force-recreate"),
            keep: args.has("--no-recreate"),
            start,
            fresh_volumes: args.has("--renew-anon-volumes"),
            grace: args.get("--timeout").map(seconds).transpose()?,
        };
        let limit = args.get("--wait-timeout").map(seconds).transpose()?;
        let limit = limit.filter(|limit| *limit > 0);
        let grace = choices.grace;
        let since = super::times::now();
        if !detached {
            install_signals();
        }
        self.converge(
            &mut engine,
            &services,
            &images,
            &scales,
            choices,
            &mut existing,
            |stack, started| {
                if wait {
                    let may_exit = stack
                        .services
                        .values()
                        .flat_map(|s| s.depends_on)
                        .filter(|(_, d)| d.condition == "service_completed_successfully")
                        .map(|(name, _)| name.as_str())
                        .collect();
                    let limit = limit.map(|limit| Duration::from_secs(limit.into()));
                    up::wait_ready(&mut Engine::new(self.base), &started, &may_exit, limit)?;
                }
                if detached {
                    return Ok(0);
                }
                let wanted = Wanted {
                    follow: true,
                    timestamps: args.has("--timestamps"),
                    since: Some(format!("{}.{:09}", since.as_secs(), since.subsec_nanos())),
                    plain: args.has("--no-color"),
                    bare: args.has("--no-log-prefix"),
                    ..Default::default()
                };
                let only: Vec<&str> = args.all("--attach").collect();
                let without: Vec<&str> = args.all("--no-attach").collect();
                let shown = |name: &str| {
                    let own = stack
                        .services
                        .get(name)
                        .and_then(|s| s.definition.get("attach"));
                    (only.is_empty() || only.contains(&name))
                        && !without.contains(&name)
                        && (names.is_empty() || names.iter().any(|n| n == name))
                        && own.and_then(Value::as_bool) != Some(false)
                };
                let abort = args.has("--abort-on-container-exit") || exit_from.is_some();
                let failure = args.has("--abort-on-container-failure");
                self.foreground(
                    &started,
                    &wanted,
                    &shown,
                    (abort, failure),
                    exit_from,
                    grace,
                )
            },
        )
    }

    pub fn handle_orphans(
        &self,
        engine: &mut Engine,
        existing: &mut Vec<Container>,
        remove: bool,
    ) -> Result<()> {
        let orphan = |c: &Container| !c.oneoff() && !self.target.declared.contains(c.service());
        if remove {
            self.target.remove_orphans(engine)?;
            existing.retain(|c| !orphan(c) && !c.oneoff());
        } else if existing.iter().any(orphan) {
            let names: Vec<&str> = existing
                .iter()
                .filter(|c| orphan(c))
                .map(|c| c.name.as_str())
                .collect();
            eprintln!(
                "bolt: warning: this project also has containers of other services: {}. Remove them with --remove-orphans",
                names.join(", ")
            );
        }
        Ok(())
    }

    /// Show the output of running services until they end or the user stops
    /// them.
    fn foreground(
        &self,
        started: &BTreeMap<String, Vec<String>>,
        wanted: &Wanted,
        shown: &dyn Fn(&str) -> bool,
        (abort, failure): (bool, bool),
        exit_from: Option<&str>,
        grace: Option<u32>,
    ) -> Result<i32> {
        let mut engine = Engine::new(self.base);
        let mut containers = state::containers(&mut engine, &self.loaded.name)?;
        containers.retain(|c| started.values().flatten().any(|id| *id == c.id));
        let (send, exits) = mpsc::channel();
        for container in &containers {
            let (send, base) = (send.clone(), self.base.to_owned());
            let container = container.clone();
            thread::spawn(move || {
                let code = wait_final(&base, &container);
                let _ = send.send((container, code));
            });
        }
        let stop = Arc::new(AtomicBool::new(false));
        let logs = {
            let (stop, wanted) = (stop.clone(), wanted.clone());
            let (base, project) = (self.base.to_owned(), self.loaded.name.clone());
            let visible = containers.iter().filter(|c| shown(c.service()));
            let visible: Vec<Container> = visible.cloned().collect();
            thread::spawn(move || output::show(&base, &project, &visible, &wanted, &stop))
        };
        let mut left = containers.len();
        let mut stopping = 0;
        let mut code = 0;
        while left > 0 {
            match exits.recv_timeout(Duration::from_millis(50)) {
                Ok((container, result)) => {
                    let status = result?;
                    left -= 1;
                    println!("{} exited with code {status}", container.name);
                    let chosen = exit_from.is_none_or(|name| name == container.service());
                    if (abort || failure && status != 0) && chosen && code == 0 {
                        // A container that Compose stopped says nothing.
                        if exit_from.is_some() || stopping == 0 {
                            code = status;
                        }
                    }
                    if stopping == 0 && (abort || failure && status != 0) {
                        stopping = 1;
                        self.halt(&containers, grace, false);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let signals = SIGNALS.load(Ordering::Relaxed);
                    if signals > 0 && stopping == 0 {
                        stopping = 1;
                        code = 130;
                        eprintln!("Stopping. Press Ctrl+C again to kill the containers.");
                        self.halt(&containers, grace, false);
                    } else if signals > 1 && stopping == 1 {
                        stopping = 2;
                        self.halt(&containers, grace, true);
                    }
                }
                Err(e) => return Err(e).context("waiting for containers"),
            }
        }
        stop.store(true, Ordering::Relaxed);
        logs.join()
            .unwrap_or_else(|_| bail!("a log reader failed"))?;
        Ok(code)
    }

    /// Stop containers in the background, so that their output stays visible.
    fn halt(&self, containers: &[Container], grace: Option<u32>, kill: bool) {
        let base = self.base.to_owned();
        let project = self.loaded.name.clone();
        let containers = containers.to_vec();
        thread::spawn(move || {
            let declared = BTreeSet::new();
            let target = Target {
                base: &base,
                project: &project,
                declared: &declared,
                dir: None,
                old_volumes: &[],
            };
            let result = target.ordered(&containers, !kill, |engine, container| {
                if kill {
                    let _ = engine.call("POST", &container.path("kill"), None);
                    Ok(())
                } else {
                    state::stop(engine, &container.id, grace)
                }
            });
            if let Err(e) = result {
                eprintln!("bolt: {e:#}");
            }
        });
    }

    pub fn scale(&self, args: Vec<String>) -> Result<i32> {
        let parsed = Args::parse(args, SCALE, &[Opt::flag("--no-deps", None)])?;
        let mut up = vec!["--detach".to_owned(), "--no-recreate".to_owned()];
        if parsed.has("--no-deps") {
            up.push("--no-deps".into());
        }
        for scale in parsed.names(1, usize::MAX)? {
            let (name, _) = scale.split_once('=').context(SCALE)?;
            up.extend([format!("--scale={scale}"), name.to_owned()]);
        }
        self.up(up, false)
    }
}

fn install_signals() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only changes an atomic counter.
        unsafe { libc::signal(signal, interrupt as *const () as libc::sighandler_t) };
    }
}

/// Wait until a container ends for good and not only between two restarts.
fn wait_final(base: &Path, container: &Container) -> Result<i32> {
    let mut engine = Engine::new(base);
    loop {
        let done = match engine.call("POST", &container.path("wait"), None) {
            Err(e) if status(&e) == Some(404) => return Ok(0),
            result => result?,
        };
        let now = match state::inspect(&mut engine, &container.id) {
            Err(e) if status(&e) == Some(404) => Json::Null,
            result => result?["State"].take(),
        };
        if now["Running"] != true && now["Restarting"] != true {
            let code = done["StatusCode"].as_i64().unwrap_or(1);
            return Ok(i32::try_from(code).unwrap_or(1));
        }
        thread::sleep(up::POLL);
    }
}

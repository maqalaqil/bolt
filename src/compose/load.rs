//! Turn a Compose file into one complete, validated project. These checks
//! match `docker compose config`. Limits of the Bolt runtime come later, in
//! the plan, so a valid file never looks invalid.
use super::{
    document,
    dotenv::Variables,
    files::{with_env_files, Opened, Reader},
    forms,
    schema::{self, Scope},
    template::Missing,
    variables,
};
use anyhow::{ensure, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    path::{Path, PathBuf},
};
use yaml_serde::{Mapping, Value};

const FILES: [&str; 4] = [
    "compose.yaml",
    "compose.yml",
    "docker-compose.yml",
    "docker-compose.yaml",
];
const OVERRIDES: [&str; 4] = [
    "compose.override.yml",
    "compose.override.yaml",
    "docker-compose.override.yml",
    "docker-compose.override.yaml",
];

#[derive(Default)]
pub(super) struct Options {
    pub files: Vec<PathBuf>,
    pub directory: Option<PathBuf>,
    pub name: Option<String>,
    pub env_files: Vec<PathBuf>,
    pub profiles: Vec<String>,
    /// Services that the command names. They need no active profile.
    pub named: Vec<String>,
    pub literal: bool,
}

/// Where the project lives and which variables it sees.
pub(super) struct Source {
    pub files: Vec<PathBuf>,
    pub dir: PathBuf,
    pub variables: Variables,
    /// The variables without those that Bolt keeps for the project, which
    /// cannot change its name. `None` if it keeps none.
    unstored: Option<Variables>,
}

pub(super) struct Loaded {
    pub name: String,
    pub dir: PathBuf,
    pub root: Mapping,
    /// Every profile the file mentions.
    pub profiles: BTreeSet<String>,
    /// A `service_started` condition asks for concurrent services. The short
    /// list of names only orders a batch.
    pub explicit_start: bool,
}

impl Loaded {
    pub fn keys(&self, section: &str) -> BTreeSet<String> {
        self.root
            .get(section)
            .and_then(Value::as_mapping)
            .map(keys)
            .unwrap_or_default()
    }
}

/// The nearest Compose file and the override file next to it.
fn find_files() -> Result<Vec<PathBuf>> {
    let pick = |dir: &Path, names: &[&str]| {
        let mut found = names.iter().map(|name| dir.join(name));
        let mut found = found.by_ref().filter(|path| path.is_file());
        let first = found.next()?;
        if let Some(other) = found.next() {
            eprintln!(
                "bolt: warning: using {} and ignoring {}",
                first.display(),
                other.display()
            );
        }
        Some(first)
    };
    let start = env::current_dir()?;
    let (dir, file) = start
        .ancestors()
        .find_map(|dir| Some((dir, pick(dir, &FILES)?)))
        .context("no Compose file in this directory or its parents. Specify -f FILE")?;
    Ok([Some(file), pick(dir, &OVERRIDES)]
        .into_iter()
        .flatten()
        .collect())
}

/// The files in `COMPOSE_FILE`, if it is set.
fn listed_files(variables: &Variables) -> Option<Vec<PathBuf>> {
    let list = variables
        .get("COMPOSE_FILE")
        .filter(|list| !list.is_empty())?;
    let separator = variables
        .get("COMPOSE_PATH_SEPARATOR")
        .filter(|text| !text.is_empty())
        .map_or(":", String::as_str);
    Some(list.split(separator).map(PathBuf::from).collect())
}

/// A stable absolute path makes control commands independent of the cwd.
fn absolute(path: &Path) -> Result<PathBuf> {
    if path == Path::new("-") {
        return Ok(path.into());
    }
    let name = path.file_name().context("missing Compose filename")?;
    let dir = std::path::absolute(path)?
        .parent()
        .context("missing project directory")?
        .canonicalize()
        .with_context(|| format!("opening {}", path.display()))?;
    Ok(dir.join(name))
}

impl Source {
    pub fn locate(base: &Path, options: &Options) -> Result<Self> {
        let mut variables: Variables = env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
            .collect();
        let cwd = env::current_dir()?;
        if let Some(path) = cwd.to_str() {
            variables
                .entry("PWD".into())
                .or_insert_with(|| path.to_owned());
        }
        let directory = options.directory.as_ref().map(|dir| {
            dir.canonicalize()
                .with_context(|| format!("opening project directory {}", dir.display()))
        });
        let directory = directory.transpose()?;
        let mut env_files = options.env_files.clone();
        if env_files.is_empty() {
            let listed = variables.get("COMPOSE_ENV_FILES").map(String::as_str);
            let listed = listed.unwrap_or_default().split(',');
            env_files.extend(listed.filter(|f| !f.is_empty()).map(PathBuf::from));
        }
        let required = !env_files.is_empty();
        let missing = Missing::default();
        let mut files = options.files.clone();
        let mut nearest = None;
        if files.is_empty() {
            // An environment file may name the Compose files.
            let here = directory.as_ref().unwrap_or(&cwd).join(".env");
            let sources = match required {
                true => env_files.clone(),
                false => vec![here.clone()],
            };
            files = listed_files(&with_env_files(&variables, &sources, required, &missing)?)
                .map_or_else(find_files, Ok)?;
            nearest = Some(here);
        }
        let files = files
            .iter()
            .map(|path| absolute(path))
            .collect::<Result<Vec<_>>>()?;
        let dir = match directory {
            Some(dir) => dir,
            None if files[0] == Path::new("-") => cwd.canonicalize()?,
            None => files[0]
                .parent()
                .context("missing project directory")?
                .into(),
        };
        if !required {
            // Below the project, the nearest .env wins over the project's own.
            let own = dir.join(".env");
            env_files.extend(
                [Some(own.clone()), nearest.filter(|path| *path != own)]
                    .into_iter()
                    .flatten(),
            );
        }
        let mut source = Self {
            files,
            dir,
            variables: with_env_files(&variables, &env_files, required, &missing)?,
            unstored: None,
        };
        if let Some(mut stored) = variables::of_project(base, || source.name(options))? {
            // The shell wins, and environment files can refer to both.
            stored.append(&mut variables);
            let again = Missing::default();
            let all = with_env_files(&stored, &env_files, required, &again)?;
            source.unstored = Some(std::mem::replace(&mut source.variables, all));
            again.warn();
        } else {
            missing.warn();
        }
        Ok(source)
    }

    pub fn lookup(&self, name: &str) -> Option<String> {
        self.variables.get(name).cloned()
    }

    fn open(&self) -> Result<Opened> {
        self.files
            .iter()
            .map(|path| Ok((path.clone(), document::read(path)?)))
            .collect()
    }

    /// The project name decides which running project a command controls.
    /// Nothing else in the files matters to those commands.
    pub fn name(&self, options: &Options) -> Result<String> {
        match self.chosen_name(options)? {
            Some(name) => Ok(name),
            None => self.declared_name(&self.open()?),
        }
    }

    /// The path that identifies a running project's file. Standard input has
    /// none, so its directory has to do.
    pub fn origin(&self) -> PathBuf {
        if self.files[0] == Path::new("-") {
            self.dir.join("-")
        } else {
            self.files[0].clone()
        }
    }

    /// The name without `-p`.
    pub fn usual_name(&self) -> Result<String> {
        self.name(&Options::default())
    }

    fn naming(&self, name: &str) -> Option<String> {
        let variables = self.unstored.as_ref().unwrap_or(&self.variables);
        variables.get(name).cloned()
    }

    fn chosen_name(&self, options: &Options) -> Result<Option<String>> {
        let Some(name) = options
            .name
            .clone()
            .or_else(|| self.naming("COMPOSE_PROJECT_NAME"))
            .filter(|name| !name.is_empty())
        else {
            return Ok(None);
        };
        check_name(&name)?;
        Ok(Some(name))
    }

    fn declared_name(&self, files: &Opened) -> Result<String> {
        let declared = files
            .iter()
            .flat_map(|(_, layers)| layers)
            .filter_map(|layer| layer.value.get("name"))
            .rfind(|name| !name.is_null());
        let name = match declared {
            None => {
                let dir = self.dir.file_name().unwrap_or_default();
                dir.to_string_lossy().into_owned()
            }
            Some(value) => super::template::expand(
                value.as_str().context("name: expected text")?,
                &|name| self.naming(name),
                &Missing::default(),
            )
            .context("name")?,
        };
        let name = clean_name(&name);
        ensure!(
            !name.is_empty(),
            "the project name is empty. Set name in the Compose file or use -p NAME"
        );
        Ok(name)
    }

    pub fn load(&mut self, options: &Options) -> Result<Loaded> {
        let files = self.open()?;
        let name = match self.chosen_name(options)? {
            Some(name) => name,
            None => self.declared_name(&files)?,
        };
        self.variables
            .insert("COMPOSE_PROJECT_NAME".into(), name.clone());
        let missing = Missing::default();
        let mut scope = Scope {
            dir: self.dir.clone(),
            home: self.lookup("HOME").map(PathBuf::from),
            warnings: Default::default(),
            partial: true,
        };
        let reader = Reader::new(&scope, &missing, options.literal);
        let root = reader.project(files, &self.dir, &self.variables, &[])?;
        let explicit_start = reader.explicit_start.get();
        // Everything is merged, so defaults can go.
        scope.partial = false;
        let Some(Value::Mapping(mut root)) =
            schema::normalize(&schema::PROJECT, Value::Mapping(root), "", &scope)?
        else {
            anyhow::bail!("the project is empty");
        };
        ensure!(
            root.contains_key("services"),
            "services: expected a mapping"
        );
        root.insert("name".into(), name.as_str().into());
        let declared = entries(&mut root, "services")
            .values()
            .filter_map(|service| service.get("profiles")?.as_sequence())
            .flatten()
            .filter_map(|name| name.as_str().map(str::to_owned))
            .collect();
        let mut profiles: BTreeSet<String> = options.profiles.iter().cloned().collect();
        if let Some(names) = self.lookup("COMPOSE_PROFILES") {
            profiles.extend(names.split(',').map(|name| name.trim().to_owned()));
        }
        Project {
            name: &name,
            source: self,
            scope: &scope,
        }
        .complete(&mut root, &profiles, &options.named)?;
        missing.warn();
        for warning in scope.warnings.take() {
            eprintln!("bolt: warning: {warning}");
        }
        Ok(Loaded {
            name,
            dir: self.dir.clone(),
            root,
            profiles: declared,
            explicit_start,
        })
    }
}

pub(super) fn check_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty() && clean_name(name) == name,
        "invalid project name {name:?}. Use lowercase letters, digits, dashes and underscores, starting with a letter or digit"
    );
    Ok(())
}

/// Reduce a name to the characters Docker allows in project names.
fn clean_name(name: &str) -> String {
    let name: String = name
        .to_lowercase()
        .chars()
        .filter(|c| matches!(c, 'a'..='z' | '0'..='9' | '_' | '-'))
        .collect();
    name.trim_start_matches(['_', '-']).to_owned()
}

/// Borrow a section as a mapping, creating it if it is absent.
pub(super) fn entries<'a>(parent: &'a mut Mapping, key: &str) -> &'a mut Mapping {
    let value = parent
        .entry(key.into())
        .or_insert_with(|| Value::Mapping(Mapping::new()));
    if !value.is_mapping() {
        *value = Value::Mapping(Mapping::new());
    }
    value.as_mapping_mut().expect("just created")
}

/// Fields whose meaning as a host path depends on a neighboring value.
pub(super) fn resolve_paths(service: &mut Value, scope: &Scope) -> Result<()> {
    if let Some(mounts) = service.get_mut("volumes").and_then(Value::as_sequence_mut) {
        for mount in mounts {
            if let Some(target) = mount.get_mut("target") {
                let path = target.as_str().unwrap_or_default();
                let clean = match path.trim_end_matches('/') {
                    "" if path.is_empty() => "",
                    "" => "/",
                    clean => clean,
                };
                *target = clean.to_owned().into();
            }
            if mount.get("type").and_then(Value::as_str) != Some("bind") {
                continue;
            }
            if let Some(source) = mount.get_mut("source") {
                let path = source.as_str().unwrap_or_default();
                if !forms::is_drive(path) {
                    *source = scope.path(path)?.into();
                }
            }
        }
    }
    if let Some(contexts) = service
        .get_mut("build")
        .and_then(|build| build.get_mut("additional_contexts"))
        .and_then(Value::as_mapping_mut)
    {
        for source in contexts.values_mut() {
            *source = forms::source(source.as_str().unwrap_or_default(), scope)?.into();
        }
    }
    Ok(())
}

struct Project<'a> {
    name: &'a str,
    source: &'a Source,
    scope: &'a Scope,
}

pub(super) fn text<'a>(value: &'a Mapping, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// Keep the last entry for each key, in order of first appearance.
fn unique(items: &mut Vec<Value>, key: impl Fn(&Value) -> Option<String>) {
    let mut slots = BTreeMap::new();
    let mut out: Vec<Value> = Vec::with_capacity(items.len());
    for item in items.drain(..) {
        match key(&item) {
            Some(name) => match slots.get(&name) {
                Some(&slot) => out[slot] = item,
                None => {
                    slots.insert(name, out.len());
                    out.push(item);
                }
            },
            None => out.push(item),
        }
    }
    *items = out;
}

impl Project<'_> {
    /// Fill in defaults and check references between sections.
    fn complete(
        &self,
        root: &mut Mapping,
        profiles: &BTreeSet<String>,
        named: &[String],
    ) -> Result<()> {
        let services = entries(root, "services");
        for name in named {
            ensure!(
                services.contains_key(name.as_str()),
                "no such service: {name}"
            );
        }
        services.retain(|key, service| {
            let Some(wanted) = service.get("profiles").and_then(Value::as_sequence) else {
                return true;
            };
            wanted.is_empty()
                || key
                    .as_str()
                    .is_some_and(|key| named.iter().any(|name| name == key))
                || profiles.contains("*")
                || wanted
                    .iter()
                    .any(|name| name.as_str().is_some_and(|name| profiles.contains(name)))
        });
        let names: BTreeSet<String> = keys(services);
        for (key, service) in services.iter_mut() {
            let name = key.as_str().unwrap_or_default();
            let service = service.as_mapping_mut().context("expected a mapping")?;
            self.service(name, service, &names)
                .with_context(|| format!("service {name}"))?;
        }
        check_cycles(services)?;
        for kind in ["networks", "volumes", "secrets", "configs", "models"] {
            let Some(section) = root.get_mut(kind).and_then(Value::as_mapping_mut) else {
                continue;
            };
            for (key, resource) in section.iter_mut() {
                let key = key.as_str().unwrap_or_default();
                if resource.is_null() {
                    *resource = Value::Mapping(Mapping::new());
                }
                let resource = resource.as_mapping_mut().context("expected a mapping")?;
                self.resource(kind, key, resource)
                    .with_context(|| format!("{kind}.{key}"))?;
            }
        }
        let references = References::of(root);
        for (kind, service, name) in references.0 {
            let known = root
                .get(kind)
                .and_then(Value::as_mapping)
                .is_some_and(|section| section.contains_key(&name));
            ensure!(
                known || (kind == "networks" && name == "default"),
                "service {service} refers to undefined {} {name:?}",
                &kind[..kind.len() - 1]
            );
        }
        Ok(())
    }

    fn service(&self, name: &str, service: &mut Mapping, names: &BTreeSet<String>) -> Result<()> {
        ensure!(
            text(service, "image").is_some_and(|image| !image.is_empty())
                || service.contains_key("build")
                || service.contains_key("provider"),
            "expected an image or a build context"
        );
        ensure!(
            !(service.contains_key("network_mode") && service.contains_key("networks")),
            "network_mode and networks exclude each other"
        );
        for field in ["command", "entrypoint"] {
            if service.get(field).is_some_and(Value::is_null) {
                service.remove(field);
            }
        }
        self.dependencies(name, service, names)?;
        self.build(service)?;
        let lookup = |name: &str| self.source.lookup(name);
        fill(service.get_mut("environment"), lookup);
        if let Some(health) = service
            .get_mut("healthcheck")
            .and_then(Value::as_mapping_mut)
        {
            let empty = |test: &Value| test.as_sequence().is_some_and(Vec::is_empty);
            if health.get("test").is_some_and(empty) {
                health.remove("test");
            }
        }
        if let Some(mounts) = service.get_mut("volumes").and_then(Value::as_sequence_mut) {
            unique(mounts, |mount| {
                mount.get("target")?.as_str().map(str::to_owned)
            });
        }
        if let Some(ports) = service.get_mut("ports").and_then(Value::as_sequence_mut) {
            for port in ports.iter_mut().filter_map(Value::as_mapping_mut) {
                port.entry("mode".into())
                    .or_insert_with(|| "ingress".into());
                port.entry("protocol".into())
                    .or_insert_with(|| "tcp".into());
            }
            unique(ports, |port| {
                let part = |key: &str| port.get(key).map(schema::scalar);
                Some(format!(
                    "{:?}",
                    ["host_ip", "published", "target", "protocol"].map(part)
                ))
            });
        }
        if let Some(devices) = service.get_mut("devices").and_then(Value::as_sequence_mut) {
            unique(devices, |device| {
                device.get("target")?.as_str().map(str::to_owned)
            });
        }
        for (kind, prefix) in [("secrets", "/run/secrets/"), ("configs", "/")] {
            let files = service.get_mut(kind).and_then(Value::as_sequence_mut);
            for file in files.into_iter().flatten() {
                let file = file.as_mapping_mut().context("expected a mapping")?;
                let source = text(file, "source").context("missing source")?;
                let target = match text(file, "target") {
                    Some(target) if target.starts_with('/') => target.to_owned(),
                    Some(target) => format!("{prefix}{target}"),
                    None => format!("{prefix}{source}"),
                };
                file.insert("target".into(), target.into());
            }
            if let Some(files) = service.get_mut(kind).and_then(Value::as_sequence_mut) {
                unique(files, |file| {
                    file.get("target")?.as_str().map(str::to_owned)
                });
            }
        }
        self.deploy(name, service)
    }

    /// Links and shared namespaces also order startup.
    fn dependencies(
        &self,
        name: &str,
        service: &mut Mapping,
        names: &BTreeSet<String>,
    ) -> Result<()> {
        let mut implied = Vec::new();
        let list = |key: &str| {
            let items = service.get(key).and_then(Value::as_sequence);
            items.into_iter().flatten().filter_map(Value::as_str)
        };
        for link in list("links") {
            implied.push((link.split(':').next().unwrap_or(link).to_owned(), true));
        }
        for source in list("volumes_from").filter(|source| !source.starts_with("container:")) {
            implied.push((source.split(':').next().unwrap_or(source).to_owned(), false));
        }
        for key in ["network_mode", "ipc", "pid"] {
            if let Some(peer) = text(service, key).and_then(|mode| mode.strip_prefix("service:")) {
                implied.push((peer.to_owned(), true));
            }
        }
        if implied.is_empty() && !service.contains_key("depends_on") {
            return Ok(());
        }
        let depends_on = entries(service, "depends_on");
        for (peer, restart) in implied {
            depends_on.entry(peer.into()).or_insert_with(|| {
                let mut dependency = Mapping::new();
                dependency.insert("condition".into(), "service_started".into());
                if restart {
                    dependency.insert("restart".into(), true.into());
                }
                Value::Mapping(dependency)
            });
        }
        for (peer, dependency) in depends_on.iter_mut() {
            let peer = peer.as_str().unwrap_or_default();
            let dependency = dependency.as_mapping_mut().context("expected a mapping")?;
            let required = dependency
                .entry("required".into())
                .or_insert_with(|| true.into())
                .as_bool()
                .unwrap_or(true);
            ensure!(
                names.contains(peer) || !required,
                "{name} depends on {peer}, which is undefined or belongs to an inactive profile"
            );
        }
        Ok(())
    }

    fn build(&self, service: &mut Mapping) -> Result<()> {
        let Some(build) = service.get_mut("build").and_then(Value::as_mapping_mut) else {
            return Ok(());
        };
        if !build.contains_key("context") {
            build.insert("context".into(), self.scope.path(".")?.into());
        }
        ensure!(
            !(build.contains_key("dockerfile") && build.contains_key("dockerfile_inline")),
            "dockerfile and dockerfile_inline exclude each other"
        );
        if !build.contains_key("dockerfile_inline") {
            build
                .entry("dockerfile".into())
                .or_insert_with(|| "Dockerfile".into());
        }
        fill(build.get_mut("args"), |name| self.source.lookup(name));
        if let Some(args) = build.get_mut("args").and_then(Value::as_mapping_mut) {
            args.retain(|_, value| !value.is_null());
        }
        Ok(())
    }

    /// Deployment settings repeat several service fields. Docker refuses
    /// different values and lets the deployment's restart policy win.
    fn deploy(&self, name: &str, service: &mut Mapping) -> Result<()> {
        let deploy = service.get("deploy").cloned().unwrap_or(Value::Null);
        let at = |path: &[&str]| path.iter().try_fold(&deploy, |value, key| value.get(*key));
        for (field, path) in [
            ("scale", &["replicas"][..]),
            ("mem_limit", &["resources", "limits", "memory"]),
            ("cpus", &["resources", "limits", "cpus"]),
            ("pids_limit", &["resources", "limits", "pids"]),
            ("mem_reservation", &["resources", "reservations", "memory"]),
        ] {
            if let (Some(direct), Some(nested)) = (service.get(field), at(path)) {
                ensure!(
                    direct == nested,
                    "{field} and deploy.{} have different values",
                    path.join(".")
                );
            }
        }
        let replicas = service.get("scale").or_else(|| at(&["replicas"]));
        let replicas = replicas.and_then(Value::as_i64).unwrap_or(1);
        ensure!(replicas >= 0, "the number of replicas is negative");
        ensure!(
            replicas < 2 || !service.contains_key("container_name"),
            "container_name allows one replica only"
        );
        let Some(condition) = at(&["restart_policy", "condition"]).and_then(Value::as_str) else {
            return Ok(());
        };
        let attempts = at(&["restart_policy", "max_attempts"]).and_then(Value::as_i64);
        let policy = match (condition, attempts) {
            ("none", _) => "no".to_owned(),
            ("on-failure", Some(n)) if n > 0 => format!("on-failure:{n}"),
            ("any", _) => "always".to_owned(),
            (other, _) => other.to_owned(),
        };
        if text(service, "restart").is_some_and(|restart| restart != policy) {
            self.scope.warn(format!(
                "service {name}: deploy.restart_policy replaces restart, so the policy is {policy}"
            ));
        }
        service.insert("restart".into(), policy.into());
        Ok(())
    }

    fn resource(&self, kind: &str, key: &str, resource: &mut Mapping) -> Result<()> {
        if let Some(Value::Mapping(external)) = resource.get("external") {
            let name = external.get("name").cloned();
            self.scope.warn(format!(
                "{kind}.{key}: external.name is deprecated. Set name and external: true"
            ));
            if let Some(name) = name {
                resource.entry("name".into()).or_insert(name);
            }
            resource.insert("external".into(), true.into());
        }
        let external = resource.get("external") == Some(&Value::Bool(true));
        if !external {
            resource.remove("external");
        }
        if kind == "volumes" && external {
            for field in ["driver", "driver_opts", "labels"] {
                ensure!(
                    !resource.contains_key(field),
                    "external and {field} exclude each other"
                );
            }
        }
        if matches!(kind, "secrets" | "configs") {
            let sources = ["file", "environment", "content"]
                .iter()
                .filter(|field| resource.contains_key(**field))
                .count();
            ensure!(
                sources == 1 || (external && sources == 0) || resource.contains_key("driver"),
                "set exactly one of file, environment, content or external"
            );
        }
        if kind != "models" {
            let default = if external {
                key.to_owned()
            } else {
                format!("{}_{key}", self.name)
            };
            resource
                .entry("name".into())
                .or_insert_with(|| default.into());
        }
        Ok(())
    }
}

/// Give null entries the caller's value, if it has one.
pub(super) fn fill(section: Option<&mut Value>, lookup: impl Fn(&str) -> Option<String>) {
    for (name, value) in section
        .and_then(Value::as_mapping_mut)
        .into_iter()
        .flatten()
    {
        if value.is_null() {
            if let Some(found) = name.as_str().and_then(&lookup) {
                *value = found.into();
            }
        }
    }
}

fn keys(section: &Mapping) -> BTreeSet<String> {
    section
        .keys()
        .filter_map(|key| key.as_str().map(str::to_owned))
        .collect()
}

fn check_cycles(services: &Mapping) -> Result<()> {
    let mut pending: BTreeMap<String, BTreeSet<String>> = services
        .iter()
        .map(|(name, service)| {
            let depends_on = service.get("depends_on").and_then(Value::as_mapping);
            (
                name.as_str().unwrap_or_default().to_owned(),
                depends_on.map(keys).unwrap_or_default(),
            )
        })
        .collect();
    let known: BTreeSet<String> = pending.keys().cloned().collect();
    for waits in pending.values_mut() {
        waits.retain(|name| known.contains(name));
    }
    while !pending.is_empty() {
        let ready: BTreeSet<String> = pending
            .iter()
            .filter(|(_, waits)| waits.is_empty())
            .map(|(name, _)| name.clone())
            .collect();
        ensure!(
            !ready.is_empty(),
            "dependency cycle between services {}",
            pending.into_keys().collect::<Vec<_>>().join(", ")
        );
        pending.retain(|name, _| !ready.contains(name));
        for waits in pending.values_mut() {
            waits.retain(|name| !ready.contains(name));
        }
    }
    Ok(())
}

/// Every (section, service, name) that a service uses.
struct References(BTreeSet<(&'static str, String, String)>);

impl References {
    fn of(root: &Mapping) -> Self {
        let mut found = BTreeSet::new();
        let services = root.get("services").and_then(Value::as_mapping);
        for (service, fields) in services.into_iter().flatten() {
            let service = service.as_str().unwrap_or_default();
            let mut add = |kind, name: Option<&str>| {
                if let Some(name) = name {
                    found.insert((kind, service.to_owned(), name.to_owned()));
                }
            };
            for kind in ["networks", "models"] {
                let used = fields.get(kind).and_then(Value::as_mapping);
                for name in used.into_iter().flat_map(Mapping::keys) {
                    add(kind, name.as_str());
                }
            }
            let list = |fields: &Value, kind: &str| {
                let items = fields.get(kind).and_then(Value::as_sequence);
                items.cloned().unwrap_or_default()
            };
            for kind in ["secrets", "configs"] {
                for file in list(fields, kind) {
                    add(kind, file.get("source").and_then(Value::as_str));
                }
            }
            for file in fields
                .get("build")
                .map(|b| list(b, "secrets"))
                .into_iter()
                .flatten()
            {
                add("secrets", file.get("source").and_then(Value::as_str));
            }
            for mount in list(fields, "volumes") {
                if mount.get("type").and_then(Value::as_str) == Some("volume") {
                    add("volumes", mount.get("source").and_then(Value::as_str));
                }
            }
        }
        Self(found)
    }
}

/// Like Docker, omit declarations that no service uses.
pub(super) fn used(root: &Mapping) -> Mapping {
    let references = References::of(root);
    root.iter()
        .map(|(kind, section)| {
            let mut section = section.clone();
            let name = kind.as_str().unwrap_or_default();
            if ["networks", "volumes", "secrets", "configs", "models"].contains(&name) {
                if let Some(entries) = section.as_mapping_mut() {
                    // Services join a declared default network implicitly.
                    entries.retain(|key, _| {
                        (name == "networks" && key.as_str() == Some("default"))
                            || references
                                .0
                                .iter()
                                .any(|(kind, _, used)| *kind == name && key.as_str() == Some(used))
                    });
                }
            }
            (kind.clone(), section)
        })
        .filter(|(kind, section)| {
            kind.as_str() == Some("services")
                || section
                    .as_mapping()
                    .is_none_or(|entries| !entries.is_empty())
        })
        .collect()
}

/// Escape dollar signs so the printed project reads back unchanged.
pub(super) fn escape(value: &Value) -> Value {
    match value {
        Value::String(text) => text.replace('$', "$$").into(),
        Value::Sequence(items) => Value::Sequence(items.iter().map(escape).collect()),
        Value::Mapping(entries) => Value::Mapping(
            entries
                .iter()
                .map(|(key, item)| (key.clone(), escape(item)))
                .collect(),
        ),
        other => other.clone(),
    }
}

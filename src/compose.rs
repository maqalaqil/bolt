//! A strict Compose subset for finite, sequential jobs. Validate the entire
//! document and resolve every image before launching the first process.
use crate::{image, job_from, registry, runtime};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

const USAGE: &str = "bolt compose [-f FILE] config [--services] | pull | up";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Project {
    services: BTreeMap<String, Service>,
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
    command: Vec<String>,
    #[serde(default)]
    depends_on: ListOrMap<Dependency>,
    #[serde(default)]
    environment: ListOrMap<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    working_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mem_limit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cpus: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pids_limit: Option<u64>,
    #[serde(default)]
    read_only: bool,
    #[serde(default = "no_network")]
    network_mode: String,
}

fn no_network() -> String {
    "none".into()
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
                        dep.condition == "service_completed_successfully",
                        "dependency {name} must use service_completed_successfully"
                    );
                    deps.insert(name.as_str());
                }
            }
        }
        Ok(deps)
    }

    fn job(&self) -> Result<runtime::Job> {
        image::validate_tag(&self.image)?;
        ensure!(
            self.network_mode == "none",
            "only network_mode: none is supported"
        );
        ensure!(
            self.command.first().is_some_and(|s| !s.is_empty()),
            "command must be a nonempty array with an executable"
        );
        let mut args = Vec::<OsString>::new();
        if self.read_only {
            args.push("--read-only".into());
        }
        for (flag, field) in [("-w", &self.working_dir), ("--hostname", &self.hostname)] {
            if let Some(value) = field {
                args.extend([flag.into(), literal(value)?.into()]);
            }
        }
        let mut names = BTreeSet::new();
        let mut add_env = |key: &str, value: &str| -> Result<()> {
            ensure!(
                !key.is_empty() && !key.contains(['=', '$', '\0']),
                "invalid environment name"
            );
            ensure!(names.insert(key.to_owned()), "duplicate variable {key}");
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
        args.push(self.image.clone().into());
        for arg in &self.command {
            args.push(literal(arg)?.into());
        }
        let mut job = job_from(args)?.1;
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
}

impl Project {
    fn plan(&self) -> Result<Vec<Step<'_>>> {
        ensure!(
            (1..=256).contains(&self.services.len()),
            "expected 1 to 256 services"
        );
        let mut pending = BTreeMap::new();
        for (name, svc) in &self.services {
            ensure!(
                name.as_bytes()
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
            steps.push(Step {
                name,
                image: &svc.image,
                job: svc.job().with_context(|| format!("service {name}"))?,
            });
        }
        Ok(steps)
    }
}

pub fn execute(base: &Path, args: Vec<OsString>) -> Result<i32> {
    if matches!(args.as_slice(), [flag] if flag == "--help" || flag == "-h") {
        println!("{USAGE}\nRun finite jobs in dependency order with network_mode: none.");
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
    let action = args.next().context(USAGE)?;
    let list = action == "config" && args.peek().is_some_and(|s| s == "--services");
    if list {
        args.next();
    }
    ensure!(
        args.next().is_none() && matches!(action.to_str(), Some("config" | "pull" | "up")),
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
    let yaml = serde_yaml_ng::from_str(&text).context("invalid Compose YAML")?;
    let project: Project =
        serde_yaml_ng::from_value(yaml).context("unsupported Compose structure")?;
    let steps = project.plan()?;
    if action == "config" {
        if list {
            for step in steps {
                println!("{}", step.name);
            }
        } else {
            print!("{}", serde_yaml_ng::to_string(&project)?);
        }
        return Ok(0);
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
        for step in steps {
            eprintln!("bolt: starting {}", step.name);
            let code = runtime::run(&images[step.image], &step.job)
                .with_context(|| format!("running {}", step.name))?;
            if code != 0 {
                eprintln!("bolt: {} exited with {code}", step.name);
                return Ok(code);
            }
        }
    }
    Ok(0)
}

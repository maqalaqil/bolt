//! The `build` settings of services, as arguments for `bolt build`.
mod preview;

use super::{
    load::{Loaded, Source},
    plan::{Notes, Rest, Service},
};
use crate::build::Lent;
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

/// One invocation of compose build. Project variables are available only
/// after the loader has resolved the project name and its environment.
#[derive(Default)]
pub(super) struct Flags {
    pub print: bool,
    pull: bool,
    no_cache: bool,
    args: BTreeMap<String, Option<String>>,
}

impl Flags {
    pub fn parse(arguments: Vec<String>) -> Result<(Self, Vec<String>)> {
        let mut flags = Self::default();
        let mut names = Vec::new();
        let mut arguments = arguments.into_iter();
        while let Some(arg) = arguments.next() {
            let (flag, inline) = arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
            match flag {
                "--print" => flags.print = crate::build::switch(flag, inline)?,
                "--pull" => flags.pull = crate::build::switch(flag, inline)?,
                "--no-cache" => flags.no_cache = crate::build::switch(flag, inline)?,
                "--build-arg" => {
                    let value = inline
                        .map(str::to_owned)
                        .or_else(|| arguments.next())
                        .context("--build-arg needs NAME or NAME=VALUE")?;
                    let (name, value) = value
                        .split_once('=')
                        .map_or((value.as_str(), None), |(k, v)| (k, Some(v.to_owned())));
                    ensure!(
                        crate::build::valid_arg_name(name),
                        "invalid build argument name"
                    );
                    flags.args.insert(name.to_owned(), value);
                }
                _ if !arg.starts_with('-') => names.push(arg),
                _ => bail!("unsupported compose build option {flag}"),
            }
        }
        Ok((flags, names))
    }

    /// Apply before planning. Cache conflicts and different builds for a
    /// shared tag must be checked against the effective settings.
    pub fn apply(&self, build: &mut Build, variables: &BTreeMap<String, String>) {
        build.pull |= self.pull;
        build.no_cache |= self.no_cache;
        for (name, value) in &self.args {
            match value.as_ref().or_else(|| variables.get(name)) {
                Some(value) => {
                    build.args.insert(name.clone(), value.clone());
                }
                None => {
                    build.args.remove(name);
                }
            }
        }
    }
}

/// BuildKit's limit for one secret.
const MAX_SECRET: u64 = 500 * 1024;

#[derive(Deserialize)]
pub(super) struct Build {
    context: String,
    dockerfile: Option<String>,
    dockerfile_inline: Option<String>,
    #[serde(default)]
    args: BTreeMap<String, String>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    additional_contexts: BTreeMap<String, String>,
    #[serde(default)]
    extra_hosts: Vec<String>,
    #[serde(default)]
    secrets: Vec<Reference>,
    #[serde(default)]
    ssh: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    platforms: Vec<String>,
    #[serde(default)]
    cache_from: Vec<String>,
    #[serde(default)]
    cache_to: Vec<String>,
    network: Option<String>,
    target: Option<String>,
    #[serde(default)]
    no_cache: bool,
    #[serde(default)]
    no_cache_filter: Vec<String>,
    #[serde(default)]
    pull: bool,
    #[serde(default)]
    privileged: bool,
    #[serde(flatten)]
    rest: Rest,
}

#[derive(Deserialize)]
struct Reference {
    source: String,
    target: Option<String>,
    #[serde(flatten)]
    rest: Rest,
}

/// A secret as the project declares it.
#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(super) struct Secret {
    file: Option<PathBuf>,
    environment: Option<String>,
    content: Option<String>,
}

impl Secret {
    fn read(&self, source: &Source) -> Result<Vec<u8>> {
        if let Some(text) = &self.content {
            return Ok(text.clone().into_bytes());
        }
        if let Some(name) = &self.environment {
            let value = source.lookup(name);
            return Ok(value
                .with_context(|| format!("{name} is not set"))?
                .into_bytes());
        }
        let path = self.file.as_ref().context("it has no value here")?;
        let file = File::open(path).with_context(|| format!("opening {path:?}"))?;
        let mut bytes = Vec::new();
        file.take(MAX_SECRET + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= MAX_SECRET, "{path:?} is too large");
        Ok(bytes)
    }
}

/// One image that the project can build.
#[derive(PartialEq)]
pub(super) struct Ready {
    pub image: String,
    pub arguments: Vec<OsString>,
    dockerfile: Option<String>,
    secrets: Vec<(String, Secret)>,
    /// Services whose images this one copies from.
    needs: Vec<String>,
    notes: Vec<String>,
}

impl Ready {
    /// What does not belong on a command line.
    pub fn lent(&self, source: &Source) -> Result<Lent> {
        let secret = |(id, secret): &(String, Secret)| {
            let value = secret.read(source);
            Ok((id.clone(), value.with_context(|| format!("secret {id}"))?))
        };
        Ok(Lent {
            dockerfile: self.dockerfile.clone(),
            secrets: self.secrets.iter().map(secret).collect::<Result<_>>()?,
        })
    }
}

/// Every build of the project, also of services that are not selected,
/// because others can use their images.
#[derive(Default)]
pub(super) struct Builds(BTreeMap<String, Result<Ready, String>>);

impl Builds {
    pub fn new(
        services: &BTreeMap<String, Service>,
        secrets: &BTreeMap<String, Secret>,
        loaded: &Loaded,
    ) -> Self {
        let image = |name: &str| {
            let service = services.get(name).filter(|service| service.build.is_some());
            service.map(|service| service.image(&loaded.name, name))
        };
        let ready = |name: &String, service: &Service| {
            let build = service
                .build
                .as_ref()?
                .ready(&image(name)?, &image, secrets);
            Some((name.clone(), build.map_err(|error| format!("{error:#}"))))
        };
        Self(services.iter().filter_map(|(n, s)| ready(n, s)).collect())
    }

    /// The builds for these services in an order that has every image before
    /// the ones that use it. Services can share one build.
    pub fn order<'a>(&self, names: impl Iterator<Item = &'a String>) -> Result<Vec<&Ready>> {
        let mut order = Vec::new();
        for name in names.filter(|name| self.0.contains_key(*name)) {
            self.add(name, &mut Vec::new(), &mut order)?;
        }
        Ok(order)
    }

    fn ready(&self, name: &str) -> Result<&Ready> {
        match self.0.get(name) {
            Some(Ok(ready)) => Ok(ready),
            Some(Err(reason)) => bail!("service {name}: {reason}"),
            None => bail!("service {name} has no build"),
        }
    }

    fn add<'a>(
        &'a self,
        name: &str,
        open: &mut Vec<String>,
        order: &mut Vec<&'a Ready>,
    ) -> Result<()> {
        let ready = self.ready(name)?;
        if let Some(same) = order.iter().find(|known| known.image == ready.image) {
            ensure!(*same == ready, "different builds for the same image");
            return Ok(());
        }
        ensure!(
            !open.iter().any(|waiting| waiting == name),
            "the builds of {} need each other",
            open.join(", ")
        );
        open.push(name.to_owned());
        for needed in &ready.needs {
            self.add(needed, open, order)?;
        }
        open.pop();
        order.push(ready);
        Ok(())
    }

    /// Check the builds of these services without running them.
    pub fn check<'a>(&self, names: impl Iterator<Item = &'a String>, notes: &Notes) -> Result<()> {
        for note in self.order(names)?.iter().flat_map(|ready| &ready.notes) {
            notes.add(note.clone());
        }
        Ok(())
    }
}

/// An option with its value.
fn pair(arguments: &mut Vec<OsString>, flag: &str, value: impl Into<OsString>) {
    arguments.extend([flag.into(), value.into()]);
}

fn local_cache(cache: &str) -> bool {
    cache.split(',').any(|part| part == "type=local")
}

impl Build {
    fn stage_filter(&self) -> Result<Option<String>> {
        let mut filter = crate::build::StageFilter::default();
        for names in &self.no_cache_filter {
            filter.add(names).context("build.no_cache_filter")?;
        }
        filter
            .check(self.no_cache)
            .context("build.no_cache_filter")?;
        Ok(filter.names())
    }

    fn ready(
        &self,
        tag: &str,
        image: &dyn Fn(&str) -> Option<String>,
        declared: &BTreeMap<String, Secret>,
    ) -> Result<Ready> {
        let mut notes = Vec::new();
        let unused = Notes::default();
        unused.check("build", &self.rest, &["provenance", "sbom"])?;
        ensure!(!self.privileged, "Bolt does not support build.privileged");
        let mut arguments: Vec<OsString> = Vec::new();
        pair(&mut arguments, "-t", tag);
        for tag in &self.tags {
            pair(&mut arguments, "-t", tag);
        }
        match (&self.dockerfile_inline, self.dockerfile.as_deref()) {
            (Some(_), _) => pair(&mut arguments, "-f", "-"),
            (None, None | Some("Dockerfile")) => {}
            // In a remote context, the builder looks for it there.
            (None, Some(file)) if self.context.starts_with('/') => {
                pair(&mut arguments, "-f", Path::new(&self.context).join(file));
            }
            (None, Some(file)) => pair(&mut arguments, "-f", file),
        }
        for (flag, values) in [("--build-arg", &self.args), ("--label", &self.labels)] {
            for (name, value) in values {
                pair(&mut arguments, flag, format!("{name}={value}"));
            }
        }
        let mut needs = Vec::new();
        for (name, source) in &self.additional_contexts {
            let source = match source.strip_prefix("service:") {
                Some(service) => {
                    let image = image(service)
                        .with_context(|| format!("service {service} has no build to copy from"))?;
                    needs.push(service.to_owned());
                    format!("docker-image://{image}")
                }
                None => source.clone(),
            };
            pair(
                &mut arguments,
                "--build-context",
                format!("{name}={source}"),
            );
        }
        for (flag, values) in [("--add-host", &self.extra_hosts), ("--ssh", &self.ssh)] {
            for value in values {
                pair(&mut arguments, flag, value);
            }
        }
        match self.network.as_deref() {
            None | Some("default") => {}
            Some("none") => pair(&mut arguments, "--network", "none"),
            Some(other) => bail!("build.network is default or none, not {other:?}"),
        }
        if let Some(target) = &self.target {
            pair(&mut arguments, "--target", target);
        }
        match &self.platforms[..] {
            [] => {}
            [platform] => pair(&mut arguments, "--platform", platform),
            _ => bail!("Bolt builds one of build.platforms at a time"),
        }
        for cache in &self.cache_from {
            if local_cache(cache) {
                pair(&mut arguments, "--cache-from", cache);
            } else {
                notes.push(format!(
                    "build.cache_from {cache} is not used, only directories are"
                ));
            }
        }
        for cache in &self.cache_to {
            ensure!(
                local_cache(cache),
                "Bolt writes a build cache to a directory, not to {cache}"
            );
            pair(&mut arguments, "--cache-to", cache);
        }
        if let Some(names) = self.stage_filter()? {
            pair(&mut arguments, "--no-cache-filter", names);
        }
        for (flag, on) in [("--no-cache", self.no_cache), ("--pull", self.pull)] {
            if on {
                arguments.push(flag.into());
            }
        }
        arguments.push(self.context.clone().into());
        let mut ids = BTreeSet::new();
        let mut secrets = Vec::new();
        for secret in &self.secrets {
            let name = &secret.source;
            // Dockerfiles set the owner and the mode where they mount it.
            unused.check("build.secrets", &secret.rest, &["uid", "gid", "mode"])?;
            let value = declared
                .get(name)
                .with_context(|| format!("undeclared secret {name}"))?;
            ensure!(
                *value != Secret::default(),
                "secret {name} is external, and Bolt has no store for those"
            );
            let id = secret.target.as_ref().unwrap_or(name);
            ensure!(ids.insert(id), "duplicate secret {id}");
            secrets.push((id.clone(), value.clone()));
        }
        notes.extend(unused.take());
        Ok(Ready {
            image: tag.to_owned(),
            arguments,
            dockerfile: self.dockerfile_inline.clone(),
            secrets,
            needs,
            notes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(args: &[&str]) -> Result<(Flags, Vec<String>)> {
        Flags::parse(args.iter().map(|arg| (*arg).to_owned()).collect())
    }

    #[test]
    fn build_flags_preserve_yaml_and_resolve_project_arguments_once() -> Result<()> {
        let (flags, names) = parse(&[
            "web",
            "--pull=false",
            "--build-arg",
            "MODE=first",
            "--no-cache",
            "--no-cache=false",
            "--build-arg=MODE=last=value",
            "--build-arg",
            "EMPTY=",
            "jobs",
            "--build-arg",
            "VERSION",
            "--build-arg",
            "MISSING",
        ])?;
        assert_eq!(names, ["web", "jobs"]);
        let mut build: Build = serde_json::from_value(json!({
            "context": ".", "pull": true,
            "args": {"MODE":"yaml", "MISSING":"old", "KEEP":"yes"}
        }))?;
        flags.apply(
            &mut build,
            &BTreeMap::from([("VERSION".into(), "v2".into())]),
        );
        assert!(build.pull && !build.no_cache);
        assert_eq!(
            build.args,
            BTreeMap::from([
                ("MODE".into(), "last=value".into()),
                ("EMPTY".into(), String::new()),
                ("VERSION".into(), "v2".into()),
                ("KEEP".into(), "yes".into()),
            ])
        );
        Ok(())
    }

    #[test]
    fn invalid_build_options_do_not_echo_values() {
        for flags in [
            &["--build-arg"][..],
            &["--build-arg=1BAD=private"],
            &["--build-arg", "--pull"],
            &["--print=private"],
            &["--pull=private"],
            &["--no-cache=private"],
            &["--network=private"],
        ] {
            let error = parse(flags).err().expect("invalid build options");
            assert!(!error.to_string().contains("private"));
        }
    }
}

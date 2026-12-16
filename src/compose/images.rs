//! The images that a project needs: found, built or pulled.
use super::{
    engine::{encode, status, Engine},
    launch::Launch,
    units,
};
use crate::{
    build,
    cli::args::{Args, Opt},
};
use anyhow::{bail, Context, Result};
use serde_json::Value as Json;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    thread,
    time::Duration,
};

const PULL: &str = "usage: bolt compose pull [-q] [--include-deps] [--ignore-buildable] [--ignore-pull-failures] [--policy missing|always] [SERVICE...]";

pub(super) fn pull_options(args: Vec<String>) -> Result<Args> {
    let known = [
        Opt::flag("--quiet", Some("-q")),
        Opt::flag("--include-deps", None),
        Opt::flag("--ignore-buildable", None),
        Opt::flag("--ignore-pull-failures", None),
        Opt::value("--policy", None),
    ];
    Args::parse(args, PULL, &known)
}

/// Image name and ID by service.
pub(super) struct Images(pub BTreeMap<String, (String, String)>);

impl Launch<'_> {
    /// Make every image available and find its ID.
    pub fn images(
        &self,
        engine: &mut Engine,
        services: &BTreeSet<&str>,
        rebuild: Option<bool>,
        pull: Option<&str>,
    ) -> Result<Images> {
        let mut found = BTreeMap::new();
        let mut wanted: BTreeMap<String, (&str, String)> = BTreeMap::new();
        for name in services {
            let service = &self.project.services[*name];
            let image = service.image(&self.loaded.name, name);
            let root = self.loaded.root.get("services");
            let own = root.and_then(|s| s.get(*name)?.get("pull_policy")?.as_str());
            let policy = pull.or(own).unwrap_or("missing").to_owned();
            wanted.entry(image).or_insert((name, policy));
        }
        let mut pulls = Vec::new();
        for (image, (name, policy)) in &wanted {
            let build = self.project.services[*name].build.as_ref();
            let known = image_id(engine, image)?;
            let builds = rebuild.unwrap_or(policy == "build" || known.is_none());
            match (build, policy.as_str()) {
                (Some(build), _) if builds => {
                    build::execute(self.base, build.arguments(image)?)?;
                }
                (Some(_), _) if known.is_none() => {
                    bail!("service {name}: image {image} is not built")
                }
                (None, policy) if refresh_after(policy)?.is_some() => {
                    let limit = refresh_after(policy)?.unwrap_or_default();
                    match known {
                        Some(id) if !stale(engine, image, limit)? => {
                            found.insert(image.clone(), id);
                        }
                        _ => pulls.push(image.clone()),
                    }
                }
                (None, "always") => pulls.push(image.clone()),
                (None, "missing" | "if_not_present") if known.is_none() => {
                    pulls.push(image.clone());
                }
                (None, "never" | "build") if known.is_none() => {
                    bail!("service {name}: image {image} does not exist locally")
                }
                (Some(_), _) | (_, "missing" | "if_not_present" | "never" | "build") => {
                    if let Some(id) = known {
                        found.insert(image.clone(), id);
                    }
                }
                (_, other) => {
                    bail!("service {name}: Bolt does not support pull policy {other:?} yet")
                }
            }
        }
        pull_all(self.base, &pulls)?;
        for image in wanted.keys() {
            if !found.contains_key(image) {
                let id = image_id(engine, image)?;
                found.insert(
                    image.clone(),
                    id.with_context(|| format!("image {image} is missing"))?,
                );
            }
        }
        let images = services.iter().map(|name| {
            let image = self.project.services[*name].image(&self.loaded.name, name);
            let id = found[&image].clone();
            ((*name).to_owned(), (image, id))
        });
        Ok(Images(images.collect()))
    }

    pub fn pull(&self, args: Vec<String>) -> Result<i32> {
        let args = pull_options(args)?;
        let services = self.selection(args.names(0, usize::MAX)?, !args.has("--include-deps"))?;
        let mut engine = Engine::new(self.base);
        let mut images = BTreeSet::new();
        for name in services {
            let service = &self.project.services[name];
            if service.build.is_none() {
                images.insert(service.image(&self.loaded.name, name));
            }
        }
        if args.get("--policy") == Some("missing") {
            let mut absent = BTreeSet::new();
            for image in images {
                if image_id(&mut engine, &image)?.is_none() {
                    absent.insert(image);
                }
            }
            images = absent;
        }
        let images: Vec<String> = images.into_iter().collect();
        match pull_all(self.base, &images) {
            Err(e) if args.has("--ignore-pull-failures") => {
                eprintln!("bolt: warning: {e:#}");
                Ok(0)
            }
            result => result.map(|()| 0),
        }
    }
}

/// The local ID of an image, if it exists.
pub(super) fn image_id(engine: &mut Engine, image: &str) -> Result<Option<String>> {
    let path = format!("/images/{}/json", encode(image));
    match engine.call("GET", &path, None) {
        Ok(found) => {
            let id = found["Id"].as_str().context("image without an ID")?;
            Ok(Some(id.to_owned()))
        }
        Err(e) if status(&e) == Some(404) => Ok(None),
        Err(e) => Err(e).with_context(|| format!("image {image}")),
    }
}

/// Pull images at the same time.
fn pull_all(base: &Path, images: &[String]) -> Result<()> {
    thread::scope(|scope| {
        let threads: Vec<_> = images
            .iter()
            .map(|image| {
                scope.spawn(move || {
                    pull_one(base, image).with_context(|| format!("pulling {image}"))
                })
            })
            .collect();
        let mut result = Ok(());
        for thread in threads {
            let done = thread
                .join()
                .unwrap_or_else(|_| bail!("a worker thread failed"));
            result = result.and(done);
        }
        result
    })
}

fn pull_one(base: &Path, image: &str) -> Result<()> {
    eprintln!(" Image {image}  Pulling");
    let mut engine = Engine::new(base);
    let path = format!("/images/create?fromImage={}", encode(image));
    progress(engine.request("POST", &path)?)?;
    eprintln!(" Image {image}  Pulled");
    Ok(())
}

/// Read progress to its end. A failure after the first line arrives inside it.
pub(super) fn progress(reply: impl std::io::Read) -> Result<()> {
    for line in std::io::BufRead::lines(std::io::BufReader::new(reply)) {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let step: Json = serde_json::from_str(&line).context("invalid progress")?;
        if let Some(error) = step["error"].as_str() {
            bail!("{error}");
        }
    }
    Ok(())
}

/// How old an image may get under this policy before `up` pulls it again.
fn refresh_after(policy: &str) -> Result<Option<Duration>> {
    Ok(match policy {
        "daily" => Some(Duration::from_secs(24 * 3600)),
        "weekly" => Some(Duration::from_secs(7 * 24 * 3600)),
        _ => policy
            .strip_prefix("every_")
            .map(units::duration)
            .transpose()?,
    })
}

/// When the image got its local name, which is when it was last pulled.
fn stale(engine: &mut Engine, image: &str, limit: Duration) -> Result<bool> {
    let found = engine.call("GET", &format!("/images/{}/json", encode(image)), None)?;
    let at = found["Metadata"]["LastTagTime"].as_str();
    let at = at.and_then(super::times::parse).map(|(seconds, _)| seconds);
    let now = super::times::now().as_secs() as i64;
    // Pull when the engine does not know.
    Ok(at.is_none_or(|at| now.saturating_sub(at) >= limit.as_secs() as i64))
}

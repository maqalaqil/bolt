//! Images of a project: build, push and save a container as an image.
use super::{
    commands::Target,
    engine::{encode, Engine},
    images::{image_id, progress},
    launch::Launch,
};
use crate::{
    build,
    cli::args::{Args, Opt},
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value as Json};
use std::collections::BTreeSet;

const PUSH: &str =
    "usage: bolt compose push [-q] [--include-deps] [--ignore-missing] [--ignore-push-failures] [SERVICE...]";
const BUILD: &str = "usage: bolt compose build [-q] [--with-dependencies] [SERVICE...]";

pub(super) fn push_options(args: Vec<String>) -> Result<Args> {
    let known = [
        Opt::flag("--quiet", Some("-q")),
        Opt::flag("--include-deps", None),
        Opt::flag("--ignore-missing", None),
        Opt::flag("--ignore-push-failures", None),
    ];
    Args::parse(args, PUSH, &known)
}

pub(super) fn build_options(args: Vec<String>) -> Result<Args> {
    let known = [
        Opt::flag("--quiet", Some("-q")),
        Opt::flag("--with-dependencies", None),
    ];
    Args::parse(args, BUILD, &known)
}

/// `host:5000/name:tag` as name and tag. A port is not a tag.
fn split(image: &str) -> (&str, &str) {
    match image.rsplit_once(':') {
        Some((name, tag)) if !tag.contains('/') => (name, tag),
        _ => (image, "latest"),
    }
}

impl Launch<'_> {
    pub fn build(&self, args: Vec<String>) -> Result<i32> {
        let args = build_options(args)?;
        let names = args.names(0, usize::MAX)?;
        let mut built = BTreeSet::new();
        for name in self.selection(names, !args.has("--with-dependencies"))? {
            let service = &self.project.services[name];
            let image = service.image(&self.loaded.name, name);
            let Some(build) = &service.build else {
                continue;
            };
            if built.insert(image.clone()) {
                build::execute(self.base, build.arguments(&image)?)
                    .with_context(|| format!("service {name}"))?;
            }
        }
        if built.is_empty() {
            eprintln!("bolt: warning: no service to build");
        }
        Ok(0)
    }

    /// Push what this project builds. Other images belong to someone else.
    pub fn push(&self, args: Vec<String>) -> Result<i32> {
        let args = push_options(args)?;
        let services = self.selection(args.names(0, usize::MAX)?, !args.has("--include-deps"))?;
        let mut engine = Engine::new(self.base);
        let mut images = BTreeSet::new();
        for name in services {
            let service = &self.project.services[name];
            let definition = self.loaded.root.get("services").and_then(|s| s.get(name));
            let named = definition.is_some_and(|d| d.get("image").is_some_and(|i| !i.is_null()));
            if service.build.is_none() {
                continue;
            }
            if !named {
                eprintln!("bolt: warning: skipped {name}, which has no image name");
                continue;
            }
            let image = service.image(&self.loaded.name, name);
            if args.has("--ignore-missing") && image_id(&mut engine, &image)?.is_none() {
                eprintln!("bolt: warning: skipped {image}, which does not exist locally");
                continue;
            }
            images.insert(image);
        }
        for image in images {
            match push(&mut engine, &image, args.has("--quiet")) {
                Err(e) if args.has("--ignore-push-failures") => {
                    eprintln!("bolt: warning: {image}: {e:#}");
                }
                result => result.with_context(|| format!("pushing {image}"))?,
            }
        }
        Ok(0)
    }
}

fn push(engine: &mut Engine, image: &str, quiet: bool) -> Result<()> {
    if !quiet {
        eprintln!(" Image {image}  Pushing");
    }
    let (name, tag) = split(image);
    ensure!(!image.contains('@'), "an image with a digest has no tag");
    let path = format!("/images/{}/push?tag={}", encode(name), encode(tag));
    progress(engine.request("POST", &path)?)?;
    if !quiet {
        eprintln!(" Image {image}  Pushed");
    }
    Ok(())
}

impl Target<'_> {
    pub fn commit(&self, args: Vec<String>) -> Result<i32> {
        let usage = "usage: bolt compose commit [-a AUTHOR] [-m MESSAGE] [-c INSTRUCTION]... [-p[=false]] [--index N] SERVICE [REPOSITORY[:TAG]]";
        let known = [
            Opt::value("--author", Some("-a")),
            Opt::value("--message", Some("-m")),
            Opt::value("--change", Some("-c")),
            Opt::value("--index", None),
            Opt::flag("--pause", Some("-p")),
        ];
        // Only boolean options take `=false`, and only this one is on at first.
        let mut pause = true;
        let mut rest = Vec::new();
        for arg in args {
            match arg.as_str() {
                "--pause=false" | "-p=false" => pause = false,
                "--pause=true" | "-p=true" => pause = true,
                _ => rest.push(arg),
            }
        }
        let args = Args::parse(rest, usage, &known)?;
        let (service, image) = match args.names(1, 2)? {
            [service] => (service, ""),
            [service, image] => (service, image.as_str()),
            _ => bail!(usage),
        };
        let mut engine = Engine::new(self.base);
        let container = self.any_replica(&mut engine, service, args.get("--index"))?;
        let mut path = format!("/commit?container={}&pause={pause}", encode(&container.id));
        if !image.is_empty() {
            let (name, tag) = split(image);
            path.push_str(&format!("&repo={}&tag={}", encode(name), encode(tag)));
        }
        for (option, name) in [("--author", "author"), ("--message", "comment")] {
            if let Some(text) = args.get(option) {
                path.push_str(&format!("&{name}={}", encode(text)));
            }
        }
        for change in args.all("--change") {
            path.push_str(&format!("&changes={}", encode(change)));
        }
        let made: Json = engine.call("POST", &path, Some(&json!({})))?;
        println!(
            "{}",
            made["Id"]
                .as_str()
                .context("the engine returned no image ID")?
        );
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::split;

    #[test]
    fn a_registry_port_is_not_a_tag() {
        assert_eq!(split("host:5000/a"), ("host:5000/a", "latest"));
        assert_eq!(split("host:5000/a:1"), ("host:5000/a", "1"));
        assert_eq!(split("a"), ("a", "latest"));
    }
}

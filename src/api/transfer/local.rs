//! Requests about stored images that read or change many files.
use super::{
    body::{Body, Chunks, Framing},
    Head, Invalid, Reply,
};
use crate::{
    api::{boolean, filters::decode_query_value, prune::Filters, query_args},
    build::prune as builds,
    image::{load, remove, save, store, usage},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::SystemTime,
};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Local {
    Load,
    Import,
    Save(Option<String>),
    Remove(String),
    Prune,
    History(String),
    Usage,
    PruneBuilds,
}

impl Local {
    pub fn find(method: &str, path: &str) -> Option<Self> {
        let name = |end: &str| {
            let encoded = path.strip_prefix("/images/")?.strip_suffix(end)?;
            decode_query_value(encoded).ok()
        };
        match (method, path) {
            ("POST", "/images/load") => Some(Self::Load),
            ("POST", "/images/prune") => Some(Self::Prune),
            ("POST", "/build/prune") => Some(Self::PruneBuilds),
            ("GET", "/images/get") => Some(Self::Save(None)),
            ("GET", "/system/df") => Some(Self::Usage),
            ("GET", _) => name("/get")
                .map(|name| Self::Save(Some(name)))
                .or_else(|| name("/history").map(Self::History)),
            ("DELETE", _) => name("").map(Self::Remove),
            _ => None,
        }
    }

    /// Whether the request body is an archive.
    pub fn streams(&self) -> bool {
        matches!(self, Self::Load | Self::Import)
    }

    /// Whether the server has to list its containers and drop idle ones first.
    pub fn needs_state(&self) -> bool {
        matches!(self, Self::Remove(_) | Self::Prune | Self::Usage)
    }
}

fn invalid(e: anyhow::Error) -> anyhow::Error {
    Invalid(format!("{e:#}")).into()
}

/// Options of a request. Each one has to be used, the rest is an error.
struct Options(HashMap<String, String>);

impl Options {
    fn parse(query: &str) -> Result<Self> {
        let args = query_args(query).map_err(invalid)?;
        let decode = |(key, value): (&str, &str)| Ok((key.to_owned(), decode_query_value(value)?));
        let args = args.into_iter().map(decode).collect::<Result<_>>();
        Ok(Self(args.map_err(invalid)?))
    }

    fn text(&mut self, key: &str) -> Option<String> {
        self.0.remove(key).filter(|value| !value.is_empty())
    }

    fn flag(&mut self, key: &str) -> Result<bool> {
        boolean(self.0.remove(key).as_deref()).map_err(invalid)
    }

    fn finish(self) -> Result<()> {
        let mut rest = self.0.into_iter().filter(|(_, value)| !value.is_empty());
        match rest.next() {
            Some((key, _)) => Err(Invalid(format!("unsupported option {key}")).into()),
            None => Ok(()),
        }
    }
}

pub(super) fn run(
    base: &Path,
    head: &Head,
    route: &Local,
    state: &Value,
    reply: &Reply,
    stream: &UnixStream,
) {
    let result = match route {
        Local::Load | Local::Import => {
            return reply.finish(receive(base, head, route, reply, stream));
        }
        Local::Save(name) => match export(base, head, name.as_deref(), stream) {
            Ok(Sent::Complete) => return,
            Ok(Sent::Broken(e)) => return eprintln!("bolt: saving images: {e:#}"),
            Err(e) => Err(e),
        },
        Local::Remove(name) => delete(base, head, name, state),
        Local::Prune => prune(base, head),
        Local::PruneBuilds => prune_builds(base, head),
        Local::History(name) => history(base, head, name),
        Local::Usage => disk(base, head, state),
    };
    reply.document(result);
}

fn receive(
    base: &Path,
    head: &Head,
    route: &Local,
    reply: &Reply,
    mut stream: &UnixStream,
) -> Result<()> {
    if head.waits {
        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    let framing = if head.chunked {
        Framing::Chunked
    } else {
        Framing::Length(head.length)
    };
    let body = Body::new(io::Cursor::new(head.body.clone()).chain(stream), framing);
    let mut options = Options::parse(&head.query)?;
    if *route == Local::Import {
        return import(base, options, body, reply);
    }
    // There are no progress bars to turn off.
    options.flag("quiet")?;
    let platform = options.text("platform");
    options.finish()?;
    ensure!(
        platform.is_none(),
        Invalid("an archive is loaded for the platform of this host".into())
    );
    for image in load::load(base, body, None)? {
        for name in image.names {
            reply.value(&json!({"stream": format!("Loaded image: {name}\n")}));
        }
    }
    Ok(())
}

/// `docker import` with an archive from the client.
fn import(base: &Path, mut options: Options, mut body: impl Read, reply: &Reply) -> Result<()> {
    let source = options.text("fromSrc").unwrap_or_default();
    ensure!(
        source == "-",
        Invalid("imports from a URL are unsupported, download the archive first".into())
    );
    let repository = options.text("repo");
    let tag = options.text("tag");
    options.finish()?;
    let repository = repository.context("choose a name for the imported image");
    let name = match (repository.map_err(invalid)?, tag) {
        (repository, Some(tag)) => format!("{repository}:{tag}"),
        (repository, None) => repository,
    };
    crate::image::name::validate_new(&name).map_err(invalid)?;
    store::prepare(base)?;
    let stage = store::stage(base)?;
    let archive = stage.0.join("archive.tar");
    let size = io::copy(&mut body, &mut std::fs::File::create(&archive)?)?;
    ensure!(size > 0, Invalid("the archive is empty".into()));
    let name = crate::image::name::canonical(&name)?;
    let _lock = crate::registry::lock(base, &name)?;
    crate::image::import_in(base, &name, &archive, base, None)?;
    let id = crate::image::resolve(base, &name)?.id();
    reply.value(&json!({"status": format!("sha256:{id}")}));
    Ok(())
}

enum Sent {
    Complete,
    /// After the start of the answer there is no way to report an error.
    Broken(anyhow::Error),
}

fn export(base: &Path, head: &Head, name: Option<&str>, stream: &UnixStream) -> Result<Sent> {
    let mut wanted: Vec<_> = name.map(str::to_owned).into_iter().collect();
    for pair in head.query.split('&').filter(|pair| !pair.is_empty()) {
        match pair.split_once('=') {
            Some(("names", value)) if name.is_none() => {
                wanted.push(decode_query_value(value).map_err(invalid)?);
            }
            Some((_, "")) => {}
            _ => return Err(Invalid("unsupported option for saving images".into()).into()),
        }
    }
    ensure!(!wanted.is_empty(), Invalid("no image to save".into()));
    let images = save::select(base, &wanted)?;
    crate::runtime::identity::enter(base)?;
    let send = || -> Result<()> {
        let mut output = Chunks::start(stream, "application/x-tar")?;
        save::save(base, &images, &mut output)?;
        Ok(output.finish()?)
    };
    Ok(send().map_or_else(Sent::Broken, |()| Sent::Complete))
}

fn users(state: &Value) -> Vec<remove::User> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let containers = state["containers"].as_array().into_iter().flatten();
    containers
        .map(|one| remove::User {
            container: text(&one["Id"]),
            image: text(&one["ImageID"]).replace("sha256:", ""),
            running: matches!(
                one["State"].as_str(),
                Some("running" | "paused" | "restarting")
            ),
        })
        .collect()
}

fn delete(base: &Path, head: &Head, name: &str, state: &Value) -> Result<Value> {
    let mut options = Options::parse(&head.query)?;
    let force = options.flag("force")?;
    // It only protects untagged parent images, which this store never keeps.
    options.flag("noprune")?;
    options.finish()?;
    crate::runtime::identity::enter(base)?;
    let removed = remove::remove(base, name, force, &users(state))?;
    Ok(Value::Array(removed.items()))
}

fn prune(base: &Path, head: &Head) -> Result<Value> {
    let filters = Filters::parse(&head.query).map_err(invalid)?;
    let cutoff = filters.cutoff(SystemTime::now()).map_err(invalid)?;
    let all = !filters.dangling().map_err(invalid)?;
    crate::runtime::identity::enter(base)?;
    let selected = |document: &Value| -> Result<bool> {
        let labels = match &document["config"]["Labels"] {
            Value::Null => Default::default(),
            labels => serde_json::from_value(labels.clone()).context("invalid image labels")?,
        };
        // Without a known age an image must not count as old.
        let old = cutoff.is_none_or(|at| usage::created_at(document).is_some_and(|t| t <= at));
        Ok(old && filters.accepts(&labels))
    };
    let selected: &dyn Fn(&Value) -> Result<bool> = &selected;
    let removed = remove::prune(base, all.then_some(selected))?;
    Ok(json!({"ImagesDeleted": removed.items(), "SpaceReclaimed": removed.space}))
}

fn prune_builds(base: &Path, head: &Head) -> Result<Value> {
    let mut options = Options::parse(&head.query)?;
    let all = options.flag("all")?;
    let filters = options.text("filters");
    let filters = Filters::read(filters.as_deref().unwrap_or("{}")).map_err(invalid)?;
    ensure!(
        filters.only_time(),
        Invalid("only the until filter works for build caches".into())
    );
    let sizes = ["max-used-space", "reserved-space", "keep-storage"];
    let mut sizes = sizes.map(|key| options.text(key)).into_iter().flatten();
    let keep = sizes.next().map(|size| builds::size(&size));
    options.finish()?;
    let limits = builds::Limits {
        all,
        until: filters.cutoff(SystemTime::now()).map_err(invalid)?,
        keep: keep.transpose().map_err(invalid)?.filter(|size| *size > 0),
    };
    crate::runtime::identity::enter(base)?;
    let pruned = builds::prune(base, &limits)?;
    Ok(json!({"CachesDeleted": pruned.removed, "SpaceReclaimed": pruned.space}))
}

fn history(base: &Path, head: &Head, name: &str) -> Result<Value> {
    Options::parse(&head.query)?.finish()?;
    crate::runtime::identity::enter(base)?;
    Ok(Value::Array(usage::history(base, name)?))
}

fn disk(base: &Path, head: &Head, state: &Value) -> Result<Value> {
    let mut wanted = Vec::new();
    for pair in head.query.split('&').filter(|pair| !pair.is_empty()) {
        match pair.split_once('=') {
            Some(("type", kind @ ("container" | "image" | "volume" | "build-cache"))) => {
                wanted.push(kind);
            }
            _ => return Err(Invalid("unsupported disk usage option".into()).into()),
        }
    }
    let wants = |kind: &str| wanted.is_empty() || wanted.contains(&kind);
    crate::runtime::identity::enter(base)?;
    let containers = state["containers"].as_array().cloned().unwrap_or_default();
    let mut answer = json!({
        "LayersSize": 0, "Images": [], "Containers": [], "Volumes": [], "BuildCache": []
    });
    if wants("image") {
        let mut counts = HashMap::new();
        for user in users(state) {
            *counts.entry(user.image).or_default() += 1;
        }
        let (size, images) = usage::images(base, &counts)?;
        answer["LayersSize"] = json!(size);
        answer["Images"] = json!(images);
    }
    if wants("volume") {
        answer["Volumes"] = volumes(base, state, &containers)?;
    }
    if wants("build-cache") {
        answer["BuildCache"] = json!(builds::report(base)?);
    }
    if wants("container") {
        answer["Containers"] = json!(containers);
    }
    Ok(answer)
}

fn volumes(base: &Path, state: &Value, containers: &[Value]) -> Result<Value> {
    let mounts = containers
        .iter()
        .flat_map(|one| one["Mounts"].as_array().into_iter().flatten());
    let used: Vec<_> = mounts.map(|mount| &mount["Name"]).collect();
    let volumes = state["volumes"]["Volumes"].as_array().into_iter().flatten();
    volumes
        .map(|volume| {
            let name = volume["Name"].as_str().context("invalid volume")?;
            let size = usage::space(&base.join("volumes").join(name))?;
            let count = used
                .iter()
                .filter(|other| **other == &volume["Name"])
                .count();
            let mut volume = volume.clone();
            volume["UsageData"] = json!({"Size": size, "RefCount": count});
            Ok(volume)
        })
        .collect::<Result<Vec<_>>>()
        .map(Value::Array)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_slow_image_requests_leave_the_daemon() {
        let name = || "host:5000/a/b:1".to_owned();
        for (method, path, expected) in [
            ("POST", "/images/load", Some(Local::Load)),
            ("POST", "/images/prune", Some(Local::Prune)),
            ("GET", "/images/get", Some(Local::Save(None))),
            (
                "GET",
                "/images/host:5000/a/b:1/get",
                Some(Local::Save(Some(name()))),
            ),
            (
                "GET",
                "/images/host:5000%2Fa%2Fb:1/history",
                Some(Local::History(name())),
            ),
            (
                "DELETE",
                "/images/host:5000/a/b:1",
                Some(Local::Remove(name())),
            ),
            ("GET", "/system/df", Some(Local::Usage)),
            ("POST", "/build/prune", Some(Local::PruneBuilds)),
            ("GET", "/images/json", None),
            ("GET", "/images/a/json", None),
            ("POST", "/images/a/tag", None),
            ("DELETE", "/containers/a", None),
        ] {
            assert_eq!(Local::find(method, path), expected, "{method} {path}");
        }
    }

    #[test]
    fn unknown_options_are_errors() {
        let mut options = Options::parse("force=1&noprune=&x=").unwrap();
        assert!(options.flag("force").unwrap());
        assert!(options.finish().is_ok());
        assert!(Options::parse("x=1").unwrap().finish().is_err());
        assert!(Options::parse("force=maybe")
            .unwrap()
            .flag("force")
            .is_err());
    }
}

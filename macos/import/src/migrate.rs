//! Reads the other engine on the Mac and sends to Bolt. The other engine is
//! only read: a volume is read through a helper container that never runs and
//! is removed again, and nothing of the user's is stopped.
#[allow(dead_code)]
#[path = "../../../src/migrate/select.rs"]
mod select;
#[path = "../../../src/migrate/source.rs"]
mod source;

use crate::client::Client;
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use source::Source;
use std::{collections::BTreeMap, io::Read, path::PathBuf, time::Duration};

const USAGE: &str = "usage: bolt import --from docker|orbstack|kiri|SOCKET [--to SOCKET] \
                     [--image NAME]... [--replace] [--volumes | --volume NAME...] [--dry-run]";
// An image of several gigabytes can take this long through the VM.
const TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Default, PartialEq)]
struct Options {
    from: String,
    to: Option<PathBuf>,
    images: Vec<String>,
    volumes: Vec<String>,
    all_volumes: bool,
    replace: bool,
    dry_run: bool,
}

fn parse(args: &[String]) -> Result<Options> {
    let mut options = Options::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (key, inline) = match arg.split_once('=') {
            Some((key, value)) if key.starts_with("--") => (key, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };
        let mut value = || -> Result<String> {
            match inline.clone() {
                Some(value) => Ok(value),
                None => args
                    .next()
                    .cloned()
                    .with_context(|| format!("{key} needs a value")),
            }
        };
        match key {
            "--from" => options.from = value()?,
            "--to" => options.to = Some(value()?.into()),
            "--image" => options.images.push(value()?),
            "--volume" => options.volumes.push(value()?),
            "--volumes" if inline.is_none() => options.all_volumes = true,
            "--replace" if inline.is_none() => options.replace = true,
            "--dry-run" if inline.is_none() => options.dry_run = true,
            "-h" | "--help" => bail!("{USAGE}"),
            _ => bail!("unknown argument {arg:?}\n{USAGE}"),
        }
    }
    ensure!(!options.from.is_empty(), "{USAGE}");
    Ok(options)
}

/// Bolt's API socket on this Mac.
fn default_socket() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("BOLT_ENGINE_DIR") {
        return Ok(PathBuf::from(dir).join("docker.sock"));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join("Library/Application Support/Bolt/Linux/docker.sock"))
}

/// Percent-encode one path segment or query value.
fn escape(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Every tagged image of the engine with its size, or the wanted ones.
fn images(listed: &Value, wanted: &[String]) -> Result<Vec<(String, u64)>> {
    let mut found = BTreeMap::new();
    for entry in listed.as_array().context("unexpected image list")? {
        let size = entry["Size"].as_u64().unwrap_or(0);
        for tag in entry["RepoTags"].as_array().into_iter().flatten() {
            // Untagged images are build leftovers without a name to keep.
            if let Some(tag) = tag.as_str().filter(|tag| !tag.contains("<none>")) {
                found.insert(tag.to_owned(), size);
            }
        }
    }
    if wanted.is_empty() {
        return Ok(found.into_iter().collect());
    }
    wanted
        .iter()
        .map(|name| {
            let latest = format!("{name}:latest");
            let key = [name, &latest]
                .into_iter()
                .find(|key| found.contains_key(*key))
                .with_context(|| format!("the engine has no image {name}"))?;
            Ok((key.clone(), found[key]))
        })
        .collect()
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

struct Bolt(Client);

impl Bolt {
    fn open(path: PathBuf) -> Result<Self> {
        let mut bolt = Self(Client::new(&path, Some(TIMEOUT)));
        let version = bolt.0.json("GET", "/version", None).with_context(|| {
            format!(
                "Bolt's engine does not answer at {}. Start it with: bolt engine start",
                path.display()
            )
        })?;
        ensure!(
            version["Platform"]["Name"] == "Bolt",
            "{} is not Bolt's engine",
            path.display()
        );
        Ok(bolt)
    }

    /// True if Bolt answers 200 for this resource.
    fn has(&mut self, target: &str) -> Result<bool> {
        let reply = self.0.send("GET", target, None)?;
        Ok(match reply.status() {
            200 => true,
            404 => false,
            _ => {
                reply.success()?;
                false
            }
        })
    }

    fn free(&mut self) -> Result<u64> {
        let space = self.0.json("POST", "/bolt/import/space", None)?;
        space["Free"]
            .as_u64()
            .context("Bolt did not report its free space")
    }

    fn upload(&mut self, target: &str, body: &mut dyn Read) -> Result<Value> {
        let mut reply = self
            .0
            .send_stream(target, "application/x-tar", body)?
            .success()?;
        let mut text = String::new();
        reply.read_to_string(&mut text)?;
        serde_json::from_str(&text).context("invalid answer from Bolt")
    }
}

pub(crate) fn execute(args: &[String]) -> Result<u8> {
    let options = parse(args)?;
    let mut source = Source::open(&options.from)?;
    let mut bolt = Bolt::open(match &options.to {
        Some(path) => path.clone(),
        None => default_socket()?,
    })?;
    let mut failed = 0;
    // Someone who only names volumes does not want every image.
    if options.volumes.is_empty() || !options.images.is_empty() {
        failed += copy_images(&mut source, &mut bolt, &options)?;
    }
    if options.all_volumes || !options.volumes.is_empty() {
        failed += copy_volumes(&mut source, &mut bolt, &options)?;
    }
    Ok(u8::from(failed > 0))
}

fn copy_images(source: &mut Source, bolt: &mut Bolt, options: &Options) -> Result<usize> {
    let mut todo = Vec::new();
    for (name, size) in images(&source.json("/images/json")?, &options.images)? {
        if !options.replace && bolt.has(&format!("/images/{}/json", escape(&name)))? {
            println!("{name}  kept, Bolt already has this name");
        } else if options.dry_run {
            println!("{name}  would copy, {}", megabytes(size));
        } else {
            todo.push((name, size));
        }
    }
    let needed: u64 = todo.iter().map(|(_, size)| size).sum();
    if needed > 0 {
        let free = bolt.free()?;
        ensure!(
            needed < free,
            "the images need about {} and Bolt's Linux disk has {} free. Remove images that Bolt no longer needs, name fewer images with --image, or enlarge the disk with: bolt engine set --disk GIB && bolt engine restart",
            megabytes(needed),
            megabytes(free)
        );
    }
    let mut failed = 0;
    for (name, _) in &todo {
        let target = format!(
            "/bolt/import/image?name={}{}",
            escape(name),
            if options.replace { "&replace=1" } else { "" }
        );
        let copied = source
            .stream(&format!("/images/{}/get", escape(name)))
            .and_then(|mut archive| bolt.upload(&target, &mut archive));
        match copied {
            Ok(answer) => println!("{name}  copied, {}", answer["Id"].as_str().unwrap_or("?")),
            Err(e) => {
                // One damaged image must not stop the others.
                eprintln!("bolt: {name}: {e:#}");
                failed += 1;
            }
        }
    }
    if todo.is_empty() && !options.dry_run && failed == 0 {
        println!("nothing to copy from {}", source.name);
    }
    Ok(failed)
}

fn copy_volumes(source: &mut Source, bolt: &mut Bolt, options: &Options) -> Result<usize> {
    let names = select::plan(&source.json("/volumes")?, &options.volumes)?;
    let mut failed = 0;
    for name in &names {
        if bolt.has(&format!("/volumes/{}", escape(name)))? {
            println!("volume {name}  kept, Bolt already has this name");
        } else if options.dry_run {
            println!("volume {name}  would copy");
        } else if let Err(e) = copy_volume(source, bolt, name) {
            eprintln!("bolt: volume {name}: {e:#}");
            failed += 1;
        } else {
            println!("volume {name}  copied");
        }
    }
    if names.is_empty() {
        println!("{} has no named volumes", source.name);
    }
    Ok(failed)
}

fn copy_volume(source: &mut Source, bolt: &mut Bolt, name: &str) -> Result<()> {
    if let Some(user) = select::user(&source.json("/containers/json")?, name) {
        bail!("container {user} is using it. Stop that container first");
    }
    let body = select::helper(&source.json("/images/json")?, name)?;
    let helper = source.create(&body)?;
    let target = format!("/bolt/import/volume?name={}", escape(name));
    let result = source
        .stream(&select::archive_of(&helper))
        .and_then(|mut archive| bolt.upload(&target, &mut archive));
    let removed = source.remove(&helper);
    result?;
    removed.with_context(|| format!("removing the helper container {helper}"))
}

#[cfg(test)]
mod tests;

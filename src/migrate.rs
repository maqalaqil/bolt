//! `bolt import --from ENGINE`: copy images from another engine into the
//! store. The engine is only read, and an image that Bolt already has under
//! the same name stays unless the user asks to replace it.
mod source;
use crate::{
    cli::{
        args::{Args, Opt},
        escape,
    },
    image,
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use source::Source;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    path::Path,
};

const USAGE: &str =
    "usage: bolt import --from docker|orbstack|kiri|SOCKET [--image NAME]... [--replace] [--dry-run]";

/// Tell this form from `bolt import TAG ARCHIVE`.
pub fn selected(first: &OsString) -> bool {
    first
        .to_str()
        .is_some_and(|arg| arg == "--from" || arg.starts_with("--from="))
}

#[derive(Debug, PartialEq)]
enum Step {
    Copy,
    /// The name exists in Bolt already.
    Keep,
}

#[derive(Debug, PartialEq)]
struct Image {
    name: String,
    size: u64,
    step: Step,
}

/// Decide about every tagged image of the engine, or about the wanted ones.
fn plan(
    listed: &Value,
    wanted: &[String],
    present: impl Fn(&str) -> bool,
    replace: bool,
) -> Result<Vec<Image>> {
    let mut found = BTreeMap::new();
    for entry in listed.as_array().context("unexpected image list")? {
        let size = entry["Size"].as_u64().unwrap_or(0);
        for tag in entry["RepoTags"].as_array().into_iter().flatten() {
            // Untagged images are build leftovers without a name to keep.
            if let Some(tag) = tag.as_str().filter(|tag| !tag.contains("<none>")) {
                found.insert(image::name::canonical(tag)?.into_owned(), size);
            }
        }
    }
    let names: BTreeSet<String> = if wanted.is_empty() {
        found.keys().cloned().collect()
    } else {
        let name = |name: &String| -> Result<String> {
            let exact = image::name::canonical(name)?.into_owned();
            let latest = format!("{exact}:latest");
            Ok(match found.contains_key(&exact) {
                false if found.contains_key(&latest) => latest,
                _ => exact,
            })
        };
        wanted.iter().map(name).collect::<Result<_>>()?
    };
    names
        .into_iter()
        .map(|name| {
            let size = *found
                .get(&name)
                .with_context(|| format!("the engine has no image {name}"))?;
            let step = match present(&name) && !replace {
                true => Step::Keep,
                false => Step::Copy,
            };
            Ok(Image { name, size, step })
        })
        .collect()
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

pub fn execute(store: &Path, args: Vec<OsString>) -> Result<i32> {
    let args = args
        .into_iter()
        .map(|arg| arg.into_string())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| anyhow::anyhow!("arguments must be UTF-8"))?;
    let known = [
        Opt::value("--from", None),
        Opt::value("--image", None),
        Opt::flag("--replace", None),
        Opt::flag("--dry-run", None),
    ];
    let args = Args::parse(args, USAGE, &known)?;
    ensure!(args.names().is_empty(), USAGE);
    let wanted: Vec<_> = args.all("--image").map(str::to_owned).collect();
    let mut source = Source::open(args.get("--from").context(USAGE)?)?;
    let listed = source.json("/images/json")?;
    let present = |name: &str| image::resolve(store, name).is_ok();
    let images = plan(&listed, &wanted, present, args.has("--replace"))?;
    let mut failed = 0;
    for image in &images {
        let name = &image.name;
        match image.step {
            Step::Keep => println!("{name}  kept, Bolt already has this name"),
            Step::Copy if args.has("--dry-run") => {
                println!("{name}  would copy, {}", megabytes(image.size));
            }
            Step::Copy => match copy(store, &mut source, name) {
                Ok(id) => println!("{name}  copied, sha256:{id}"),
                Err(e) => {
                    // One damaged image must not stop the others.
                    eprintln!("bolt: {name}: {e:#}");
                    failed += 1;
                }
            },
        }
    }
    if images.is_empty() {
        println!("{} has no tagged images", source.name);
    }
    Ok(i32::from(failed > 0))
}

fn copy(store: &Path, source: &mut Source, name: &str) -> Result<String> {
    let archive = source.stream(&format!("/images/{}/get", escape(name)))?;
    let loaded = image::load::load(store, archive, Some(name))?;
    Ok(loaded
        .into_iter()
        .next()
        .context("the engine sent no image")?
        .id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names(wanted: &[&str], replace: bool) -> Result<Vec<(String, bool)>> {
        let listed = json!([
            {"Size": 10, "RepoTags": ["app:1", "docker.io/library/alpine:3.22"]},
            {"Size": 20, "RepoTags": ["web:latest"]},
            {"Size": 30, "RepoTags": ["<none>:<none>"]},
            {"Size": 40, "RepoTags": null}
        ]);
        let wanted: Vec<_> = wanted.iter().map(|s| s.to_string()).collect();
        let images = plan(&listed, &wanted, |name| name == "app:1", replace)?;
        Ok(images
            .into_iter()
            .map(|i| (i.name, i.step == Step::Copy))
            .collect())
    }

    #[test]
    fn existing_names_are_kept_unless_replaced() {
        let kept = |name: &str, copy| (name.to_owned(), copy);
        let all = names(&[], false).unwrap();
        assert!(all.contains(&kept("app:1", false)));
        assert!(all.contains(&kept("alpine:3.22", true)));
        assert_eq!(all.len(), 3);
        assert!(names(&[], true).unwrap().contains(&kept("app:1", true)));
    }

    #[test]
    fn chosen_images_must_exist() {
        let web = names(&["web"], false).unwrap();
        assert_eq!(web.len(), 1);
        assert!(web[0].0.starts_with("web"));
        assert_eq!(names(&["library/alpine:3.22"], false).unwrap().len(), 1);
        assert!(names(&["missing"], false).is_err());
    }
}

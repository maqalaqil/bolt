//! Read and tag materialized images without starting a lazy pull, waiting
//! for an image lock, walking a rootfs, or returning execution settings.
use super::{
    boolean, error,
    filters::{decode_query_value, values},
    query_args, Http, Reply, State,
};
use crate::{image, registry};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io, path::Path};

// Bound work in the single-threaded API loop, including configured images
// whose references can be much larger than a flat archive's digest.
const MAX_TAGS: usize = 256;
const MAX_METADATA: u64 = 2 * 1024 * 1024;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Filters {
    #[serde(deserialize_with = "values")]
    reference: Vec<String>,
    #[serde(deserialize_with = "values")]
    dangling: Vec<String>,
}

impl Filters {
    fn parse(query: &str) -> Result<Self> {
        let mut args = query_args(query)?;
        // Bolt stores no intermediate build stages.
        boolean(args.remove("all"))?;
        ensure!(
            !boolean(args.remove("shared-size"))?,
            "shared image sizes are unavailable"
        );
        let filters: Self = match args.remove("filters") {
            Some(encoded) => {
                let raw = decode_query_value(encoded)?;
                ensure!(
                    raw.trim_start().starts_with('{'),
                    "expected image filters object"
                );
                serde_json::from_str(&raw)?
            }
            None => Self::default(),
        };
        ensure!(args.is_empty(), "unsupported image list option");
        for pattern in &filters.reference {
            ensure!(
                (1..=128).contains(&pattern.len())
                    && pattern
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.:-*".contains(&b))
                    && pattern.matches('*').count() <= 1,
                "expected a local reference pattern with at most one '*'"
            );
        }
        Ok(filters)
    }

    fn matches(&self, name: &str) -> bool {
        let repository = name.split_once(':').map_or(name, |(repo, _)| repo);
        self.reference.is_empty()
            || self.reference.iter().any(|pattern| {
                // Match the repository or the full local reference. A single
                // wildcard keeps the matcher linear with no backtracking.
                [name, repository]
                    .iter()
                    .any(|&s| match pattern.split_once('*') {
                        Some((start, end)) => s
                            .strip_prefix(start)
                            .is_some_and(|tail| tail.ends_with(end)),
                        None => s == pattern,
                    })
            })
    }
}

fn scan(
    base: &Path,
    filters: &Filters,
    mut visit: impl FnMut(String, image::Resolved),
) -> Result<()> {
    let entries = match fs::read_dir(base.join("tags")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let mut remaining = MAX_METADATA;
    for (index, entry) in entries.enumerate() {
        ensure!(index < MAX_TAGS, "too many local tags");
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .ok()
            .context("invalid tag")?;
        if !filters.matches(&name) {
            continue;
        }
        let meta = entry.metadata()?;
        ensure!(meta.is_file(), "invalid tag file");
        remaining = remaining
            .checked_sub(meta.len())
            .context("too much image metadata")?;
        let resolved = image::resolve(base, &name)?;
        visit(name, resolved);
    }
    Ok(())
}

fn local_images(base: &Path, filters: &Filters) -> Result<BTreeMap<String, Vec<String>>> {
    let mut images = BTreeMap::<String, Vec<String>>::new();
    scan(base, filters, |name, record| {
        let id = record.id();
        images.entry(format!("sha256:{id}")).or_default().push(name);
    })?;
    Ok(images)
}

pub(super) fn count(base: &Path) -> Result<usize> {
    Ok(local_images(base, &Filters::default())?.len())
}

impl State {
    pub(super) fn image_list(&self, base: &Path, query: &str) -> Result<Reply> {
        let filters = Filters::parse(query)?;
        match filters.dangling.as_slice() {
            [] => (),
            [value] => {
                if boolean(Some(value))? {
                    // Unreferenced root filesystems aren't runnable images.
                    return Ok(Http(200, json!([])));
                }
            }
            _ => anyhow::bail!("expected one dangling filter"),
        }
        let images = match local_images(base, &filters) {
            Ok(images) => images,
            Err(e) => {
                eprintln!("bolt: listing local images: {e:#}");
                return Ok(error(
                    500,
                    "could not list local images (limit 256 tags and 2 MiB of references)",
                ));
            }
        };
        let mut rows = Vec::with_capacity(images.len());
        for (id, mut tags) in images {
            tags.sort_unstable();
            let containers = self.jobs.values().filter(|c| c.image_id == id).count();
            // The store has no upstream creation time or byte-size index.
            // Leave these fields absent. SharedSize uses Docker's unknown sentinel.
            rows.push(json!({
                "Id": id, "RepoTags": tags, "RepoDigests": [], "ParentId": "",
                "Containers": containers, "SharedSize": -1, "Labels": {}
            }));
        }
        Ok(Http(200, Value::Array(rows)))
    }
}

pub(super) fn tag(base: &Path, path: &str, query: &str) -> Result<Reply> {
    let source = path
        .strip_prefix("images/")
        .and_then(|s| s.strip_suffix("/tag"))
        .context("missing source image")?;
    let source = decode_query_value(source)?;
    let source = local_name(&source);
    image::validate_tag(source)?;
    let target = target_name(query)?;

    // Resolve and pin locally. The normal API lookup may start a lazy pull.
    let pinned = match local_source(base, source) {
        Ok(Source::Found(image, _)) => image,
        Ok(Source::Missing) => return Ok(error(404, "unknown materialized image")),
        Ok(Source::Ambiguous) => return Ok(error(409, "ambiguous image ID")),
        Err(e) => {
            eprintln!("bolt: resolving image for tag: {e:#}");
            return Ok(error(500, "could not resolve local image"));
        }
    };
    Ok(
        match registry::tag_local(base, &pinned, &target, registry::TagLock::Try) {
            Ok(()) => Http(201, Value::Null),
            Err(e) => match e.downcast_ref::<io::Error>().map(io::Error::kind) {
                Some(io::ErrorKind::AlreadyExists) => error(409, "target image tag already exists"),
                Some(io::ErrorKind::WouldBlock) => {
                    error(503, "target image tag is busy, retry later")
                }
                _ => {
                    eprintln!("bolt: publishing image tag: {e:#}");
                    error(500, "could not create local image tag")
                }
            },
        },
    )
}

// Docker normalizes a single-component repository to docker.io/library/NAME.
// No other registry or namespace can be flattened without a name collision.
fn local_name(name: &str) -> &str {
    name.strip_prefix("docker.io/library/").unwrap_or(name)
}

fn target_name(query: &str) -> Result<String> {
    let mut args = query_args(query)?;
    let repo = decode_query_value(args.remove("repo").context("missing image repository")?)?;
    let repo = local_name(&repo);
    let tag = decode_query_value(args.remove("tag").unwrap_or("latest"))?;
    ensure!(args.is_empty(), "unknown image tag option");
    ensure!(
        repo.as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
            && repo
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
            && repo.split(|c: char| c.is_ascii_alphanumeric()).all(|sep| {
                matches!(sep, "" | "." | "_" | "__") || sep.bytes().all(|c| c == b'-')
            }),
        "expected a local image repository"
    );
    ensure!(
        tag.as_bytes()
            .first()
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
            && !tag.contains(':'),
        "invalid image tag"
    );
    let target = format!("{repo}:{tag}");
    image::validate_tag(&target)?;
    Ok(target)
}

pub(super) enum Source {
    Found(image::Resolved, Vec<String>),
    Missing,
    Ambiguous,
}

fn present(base: &Path, directory: &str, tag: &str) -> Result<bool> {
    match fs::symlink_metadata(base.join(directory).join(tag)) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn local_source(base: &Path, source: &str) -> Result<Source> {
    image::validate_tag(source)?;
    // An exact local name wins even when it looks like an ID. A pending
    // source must never silently resolve to another image or start a pull.
    if present(base, "tags", source)? {
        return Ok(Source::Found(
            image::resolve(base, source)?,
            vec![source.into()],
        ));
    }
    if present(base, "pending", source)? {
        return Ok(Source::Missing);
    }

    if let Some(image) = latest_candidate(base, source)? {
        return Ok(Source::Found(image, vec![format!("{source}:latest")]));
    }

    let prefix = source.strip_prefix("sha256:").unwrap_or(source);
    if (12..=64).contains(&prefix.len()) && prefix.bytes().all(|c| c.is_ascii_hexdigit()) {
        let prefix = prefix.to_ascii_lowercase();
        let mut found = Source::Missing;
        // Retain the resolved record, not a name which could be reassigned
        // before publication. Multiple tags for one ID are unambiguous.
        scan(base, &Filters::default(), |name, image| {
            let id = image.id();
            if id.starts_with(&prefix) {
                match &mut found {
                    Source::Missing => found = Source::Found(image, vec![name]),
                    Source::Found(first, tags) if first.id() == id => tags.push(name),
                    _ => found = Source::Ambiguous,
                }
            }
        })?;
        if let Source::Found(_, tags) = &mut found {
            tags.sort_unstable();
        }
        return Ok(found);
    }
    Ok(Source::Missing)
}

// Only after excluding both an exact tag and an exact pending pull. Docker
// tag stores an omitted target suffix as :latest, while native Bolt keeps
// the original spelling of a bare tag.
pub(super) fn latest_candidate(base: &Path, name: &str) -> Result<Option<image::Resolved>> {
    if name.contains(':') || name.len() + ":latest".len() > 128 {
        return Ok(None);
    }
    let tag = format!("{name}:latest");
    present(base, "tags", &tag)?
        .then(|| image::resolve(base, &tag))
        .transpose()
}

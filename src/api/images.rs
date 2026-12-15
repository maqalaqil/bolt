//! Read already-published local tags. Listing must never trigger a lazy pull,
//! wait on an image lock, walk a rootfs, or return execution settings.
use super::{
    boolean, error,
    filters::{decode_query_value, values},
    query_args, Http, Reply, State,
};
use crate::image;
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

fn local_images(base: &Path, filters: &Filters) -> Result<BTreeMap<String, Vec<String>>> {
    let mut images = BTreeMap::<String, Vec<String>>::new();
    let entries = match fs::read_dir(base.join("tags")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(images),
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
        let id = image::resolve(base, &name)?.id();
        images.entry(format!("sha256:{id}")).or_default().push(name);
    }
    Ok(images)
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

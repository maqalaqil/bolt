//! Read and tag materialized images without starting a lazy pull, waiting
//! for an image lock, walking a rootfs, or returning execution settings.
use super::{
    boolean, error,
    filters::{decode_query_value, values},
    labels, query_args, Http, Reply, State,
};
use crate::{image, registry};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io, path::Path};

// Bound work in the single-threaded API loop, including configured images
// whose references can be much larger than a flat archive's digest.
const MAX_TAGS: usize = 1024;
const MAX_METADATA: u64 = 8 * 1024 * 1024;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Filters {
    #[serde(deserialize_with = "values")]
    reference: Vec<String>,
    #[serde(deserialize_with = "values")]
    dangling: Vec<String>,
    label: labels::Filter,
}

impl Filters {
    fn parse(query: &str) -> Result<(Self, bool)> {
        let mut args = query_args(query)?;
        // Bolt stores no intermediate build stages.
        boolean(args.remove("all"))?;
        let shared = boolean(args.remove("shared-size"))?;
        ensure!(
            !boolean(args.remove("only_ids"))?,
            "image lists always contain complete records"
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
                (1..=512).contains(&pattern.len())
                    && pattern
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.:/@-*?".contains(&b)),
                "expected an image name pattern with optional '*' and '?'"
            );
        }
        Ok((filters, shared))
    }

    // Compare with the stored name, its repository and, as Docker does for
    // patterns that name Docker Hub, the fully spelled reference.
    fn matches(&self, name: &str) -> bool {
        self.reference.is_empty()
            || self.reference.iter().any(|pattern| {
                let pattern = pattern
                    .strip_prefix("docker.io/library/")
                    .or_else(|| pattern.strip_prefix("docker.io/"))
                    .unwrap_or(pattern);
                glob(pattern.as_bytes(), name.as_bytes())
                    || glob(pattern.as_bytes(), image::name::repository(name).as_bytes())
            })
    }
}

/// Shell-style matching within path components. `*` and `?` never match a
/// slash. Only the last `*` is retried, so the work stays quadratic at most.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, t));
                p += 1;
                continue;
            }
            Some(b'?') if text[t] != b'/' => {
                p += 1;
                t += 1;
                continue;
            }
            Some(&c) if c == text[t] => {
                // A star cannot reach past a slash that it would need to eat.
                if c == b'/' {
                    star = None;
                }
                p += 1;
                t += 1;
                continue;
            }
            _ => {}
        }
        match star {
            Some((at, from)) if text[from] != b'/' => {
                star = Some((at, from + 1));
                p = at + 1;
                t = from + 1;
            }
            _ => return false,
        }
    }
    pattern[p..].iter().all(|c| *c == b'*')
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
        let name = image::name::from_entry(entry.file_name())?;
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

type Images = BTreeMap<String, (image::Resolved, Vec<String>)>;

fn local_images(base: &Path, filters: &Filters) -> Result<Images> {
    let mut images = Images::new();
    scan(base, filters, |name, record| {
        let id = format!("sha256:{}", record.id());
        let image = images.entry(id);
        image.or_insert((record, Vec::new())).1.push(name);
    })?;
    Ok(images)
}

pub(super) fn count(base: &Path) -> Result<usize> {
    Ok(local_images(base, &Filters::default())?.len())
}

impl State {
    pub(super) fn image_list(&self, base: &Path, query: &str) -> Result<Reply> {
        let (filters, shared) = Filters::parse(query)?;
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
                    "could not list local images (limit 1024 tags and 8 MiB of references)",
                ));
            }
        };
        let mut rows = Vec::with_capacity(images.len());
        for (id, (record, mut tags)) in images {
            tags.sort_unstable();
            let containers = self.jobs.values().filter(|c| c.image_id == id).count();
            let facts = match record.facts(base) {
                Ok(facts) => facts,
                Err(e) => {
                    eprintln!("bolt: listing {id}: {e:#}");
                    return Ok(error(500, &format!("the store no longer has all of {id}")));
                }
            };
            if !filters
                .label
                .matches_with(|key| facts.labels.get(key).and_then(Value::as_str))
            {
                continue;
            }
            let mut row = json!({
                "Id": id, "RepoDigests": record.digests(&tags), "RepoTags": tags, "ParentId": "",
                "Containers": containers, "Labels": facts.labels
            });
            // A missing SharedSize tells the worker to compare all images.
            if !shared {
                row["SharedSize"] = json!(-1);
            }
            // An imported root may have no creation date. A transfer
            // worker fills missing legacy sizes outside the API loop.
            if let Some(created) = facts.created {
                row["Created"] = json!(created);
            }
            if let Some(size) = facts.size {
                row["Size"] = json!(size);
            }
            rows.push(row);
        }
        Ok(Http(200, Value::Array(rows)))
    }
}

/// Image list returns an array, while inspect returns one object.
pub(super) fn needs_measurement(rows: &Value) -> bool {
    let missing = |row: &Value| row.get("Size").is_none();
    match rows {
        Value::Array(images) => images
            .iter()
            .any(|row| missing(row) || row.get("SharedSize").is_none()),
        Value::Object(_) => missing(rows),
        _ => false,
    }
}

/// Only the transfer process walks old trees. A concurrent retag must
/// never cause a different image's size to appear in this snapshot.
pub(super) fn measure_missing(base: &Path, mut rows: Value) -> Result<Value> {
    crate::runtime::identity::enter(base)?;
    let _lease = image::layers::lease(base)?;
    if let Value::Array(list) = &mut rows {
        if list.iter().any(|row| row.get("SharedSize").is_none()) {
            // Include images hidden by the filters. The worker takes a new
            // bounded snapshot and joins by immutable ID, never by tag.
            let all = local_images(base, &Filters::default())?;
            let selected = list.iter().filter_map(|row| row["Id"].as_str()).collect();
            let sizes = image::usage::image_sizes(
                base,
                all.iter().map(|(id, (record, _))| (id.as_str(), record)),
                &selected,
            )?;
            for row in list {
                let id = row["Id"].as_str().context("missing image ID")?;
                if let Some((total, shared)) = sizes.get(id) {
                    row["Size"] = json!(total);
                    row["SharedSize"] = json!(shared);
                } else {
                    row["SharedSize"] = json!(-1);
                }
            }
            return Ok(rows);
        }
    }
    let images = match &mut rows {
        Value::Array(images) => images.as_mut_slice(),
        row => std::slice::from_mut(row),
    };
    for row in images {
        if row.get("Size").is_some() {
            continue;
        }
        let tags = row["RepoTags"].as_array().context("missing image tags")?;
        let record = tags
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|tag| image::resolve(base, tag).ok())
            .find(|record| row["Id"] == format!("sha256:{}", record.id()));
        if let Some(record) = record {
            match record.measure_size(base) {
                Ok(size) => row["Size"] = json!(size),
                Err(e) => eprintln!("bolt: measuring image {}: {e:#}", record.id()),
            }
        }
    }
    Ok(rows)
}

pub(super) fn tag(base: &Path, path: &str, query: &str) -> Result<Reply> {
    let source = &path_name(path, "/tag")?;
    image::name::validate(source)?;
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

/// The image name in a request path. Docker sends slashes unescaped.
pub(super) fn path_name(path: &str, action: &str) -> Result<String> {
    let name = path
        .strip_prefix("images/")
        .and_then(|s| s.strip_suffix(action))
        .context("missing image name")?;
    decode_query_value(name)
}

fn target_name(query: &str) -> Result<String> {
    let mut args = query_args(query)?;
    let repo = decode_query_value(args.remove("repo").context("missing image repository")?)?;
    let tag = decode_query_value(args.remove("tag").unwrap_or("latest"))?;
    ensure!(args.is_empty(), "unknown image tag option");
    ensure!(
        image::name::is_repository(&repo),
        "invalid image repository"
    );
    ensure!(image::name::valid_label(&tag), "invalid image tag");
    let target = format!("{repo}:{tag}");
    image::name::validate_new(&target)?;
    Ok(image::name::canonical(&target)?.into_owned())
}

pub(super) enum Source {
    Found(Box<image::Resolved>, Vec<String>),
    Missing,
    Ambiguous,
}

pub(super) fn local_source(base: &Path, source: &str) -> Result<Source> {
    image::name::validate(source)?;
    // An exact local name wins even when it looks like an ID. A pending
    // source must never silently resolve to another image or start a pull.
    if image::present(base, "pending", source)? && !image::present(base, "tags", source)? {
        return Ok(Source::Missing);
    }
    let stored = image::stored_name(base, source)?;
    if image::present(base, "tags", &stored)? {
        return Ok(Source::Found(
            Box::new(image::resolve(base, source)?),
            vec![stored],
        ));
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
                    Source::Missing => found = Source::Found(Box::new(image), vec![name]),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_match_like_docker_and_stop_at_slashes() {
        for (pattern, name, expected) in [
            ("local", "local", true),
            ("*:test", "alias:test", true),
            ("al*a*:t?st", "alpha:test", true),
            ("a*b*c", "a-b-b-c", true),
            ("*", "team/app", false),
            ("*/app", "team/app", true),
            ("*/*", "team/app", true),
            ("team/a*", "team/app/x", false),
            ("example.com/*/app", "example.com/team/app", true),
            ("a?c", "a/c", false),
            ("a*", "a", true),
            ("*a", "b", false),
            ("a", "", false),
        ] {
            assert_eq!(
                glob(pattern.as_bytes(), name.as_bytes()),
                expected,
                "{pattern} {name}"
            );
        }
    }

    #[test]
    fn filters_accept_a_repository_or_a_full_reference() {
        let matches = |pattern: &str, name: &str| {
            Filters {
                reference: vec![pattern.into()],
                ..Filters::default()
            }
            .matches(name)
        };
        assert!(matches("alpine", "alpine:3.22"));
        assert!(matches("docker.io/library/alpine", "alpine:3.22"));
        assert!(matches("docker.io/team/*", "team/app:v1"));
        assert!(matches("localhost:5000/app", "localhost:5000/app:v1"));
        assert!(!matches("app", "localhost:5000/app:v1"));
    }
}

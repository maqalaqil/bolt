//! How much space images and volumes take, and how an image was made.
use super::{
    find::{entries, find, names, Match, Names},
    layers, Reference,
};
use anyhow::Result;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, DirBuilder},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Disk space of a file or everything below a directory. Files with several
/// names count once. What disappears meanwhile does not count.
pub(crate) fn space(path: &Path) -> Result<u64> {
    fn add(path: &Path, seen: &mut HashSet<(u64, u64)>) -> Result<u64> {
        let meta = match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            meta => meta?,
        };
        if !meta.is_dir() && meta.nlink() > 1 && !seen.insert((meta.dev(), meta.ino())) {
            return Ok(0);
        }
        let mut sum = meta.blocks() * 512;
        if meta.is_dir() {
            for name in entries(path)? {
                sum += add(&path.join(name), seen)?;
            }
        }
        Ok(sum)
    }
    add(path, &mut HashSet::new())
}

/// The layers of an image from the bottom to the top.
fn keys(base: &Path, reference: &Reference) -> Result<Vec<String>> {
    let root = base.join("images").join(&reference.rootfs);
    if !layers::is_stack(&root) {
        return Ok(vec![reference.rootfs.clone()]);
    }
    let layers = layers::of_root(&root)?;
    Ok(layers.iter().map(|one| one.key().to_owned()).collect())
}

/// Keep the size of a tree, so that nobody has to measure it again.
pub(super) fn record(base: &Path, stage: &Path, key: &str, size: u64) -> Result<()> {
    let directory = base.join("sizes");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)?;
    let temporary = stage.join("size");
    fs::write(&temporary, size.to_string())?;
    Ok(fs::rename(temporary, directory.join(key))?)
}

pub(super) fn recorded(base: &Path, key: &str) -> Option<u64> {
    fs::read_to_string(base.join("sizes").join(key))
        .ok()?
        .parse()
        .ok()
}

/// What an image takes without measuring anything. None for images that an
/// earlier version stored.
pub(crate) fn known(base: &Path, reference: &Reference) -> Result<Option<u64>> {
    let mut keys = keys(base, reference)?;
    keys.sort_unstable();
    keys.dedup();
    Ok(keys.iter().map(|key| recorded(base, key)).sum())
}

/// Backfill missing records under the caller's layer lease. A read-only
/// cache should not prevent us from reporting the measured size.
pub(super) fn measure(base: &Path, reference: &Reference) -> Result<u64> {
    let mut keys = keys(base, reference)?;
    keys.sort_unstable();
    keys.dedup();
    keys.iter().map(|key| measure_layer(base, key)).sum()
}

/// The caller holds a layer lease, so an unrecorded size can be cached.
fn measure_layer(base: &Path, key: &str) -> Result<u64> {
    if let Some(size) = recorded(base, key) {
        return Ok(size);
    }
    let root = base.join("images").join(key);
    root.symlink_metadata()?;
    let bytes = space(&root)?;
    if let Ok(stage) = super::store::stage(base) {
        let _ = record(base, &stage.0, key, bytes);
    }
    Ok(bytes)
}

/// Read-only measurements for history and system disk usage.
fn read_layer(base: &Path, key: &str) -> Result<u64> {
    match recorded(base, key) {
        Some(size) => Ok(size),
        None => space(&base.join("images").join(key)),
    }
}

/// Measures every layer once per request.
#[derive(Default)]
struct Sizes(HashMap<String, u64>);

impl Sizes {
    fn of(&mut self, key: &str, measure: impl FnOnce() -> Result<u64>) -> Result<u64> {
        if let Some(size) = self.0.get(key) {
            return Ok(*size);
        }
        let size = measure()?;
        self.0.insert(key.to_owned(), size);
        Ok(size)
    }
}

/// Seconds since 1970 of an RFC 3339 time, which all image tools write.
pub(crate) fn seconds(text: &str) -> Option<i64> {
    let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let marks = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')];
    let bytes = text.as_bytes();
    if marks.iter().any(|(at, mark)| bytes.get(*at) != Some(mark)) {
        return None;
    }
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let time = number(11..13)? * 3600 + number(14..16)? * 60 + number(17..19)?;
    let zone = text
        .get(19..)?
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match zone.as_bytes() {
        b"Z" => 0,
        [sign @ (b'+' | b'-'), ..] if zone.len() == 6 => {
            let minutes =
                zone.get(1..3)?.parse::<i64>().ok()? * 60 + zone.get(4..6)?.parse::<i64>().ok()?;
            if *sign == b'-' {
                -minutes * 60
            } else {
                minutes * 60
            }
        }
        _ => return None,
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Count from March, so that a leap day is the last one of a year.
    let year = if month < 3 { year - 1 } else { year };
    let days = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = year * 365 + year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400) + days;
    Some((days - 719_468) * 86_400 + time - offset)
}

/// When an image was made. Unknown for imported ones.
pub(crate) fn created(document: &Value) -> Option<i64> {
    seconds(document["created"].as_str()?)
}

pub(crate) fn created_at(document: &Value) -> Option<SystemTime> {
    let seconds = u64::try_from(created(document)?).ok()?;
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

/// The steps of an image, the last one first. Sizes are only known for images
/// that are stored as layers.
pub(crate) fn history(base: &Path, image: &str) -> Result<Vec<Value>> {
    let names = names(base)?;
    let first = match find(base, &names, image)? {
        Match::Name(name) => name,
        Match::Id(all) => all[0].clone(),
    };
    let reference = &names[&first];
    let document = reference.document(base)?;
    let keys = keys(base, reference)?;
    let mut sizes = Sizes::default();
    let mut left = keys.iter();
    let empty = [json!({"created_by": "", "comment": "imported by Bolt"})];
    let steps = match document["history"].as_array() {
        Some(steps) if !steps.is_empty() => steps.as_slice(),
        _ => &empty,
    };
    let mut rows = Vec::new();
    for step in steps {
        let size = match (step["empty_layer"] != true).then(|| left.next()).flatten() {
            Some(key) => sizes.of(key, || read_layer(base, key))?,
            None => 0,
        };
        rows.push(json!({
            "Id": "<missing>",
            "Created": created(step).unwrap_or(0),
            "CreatedBy": step["created_by"].as_str().unwrap_or(""),
            "Comment": step["comment"].as_str().unwrap_or(""),
            "Tags": null,
            "Size": size
        }));
    }
    rows.reverse();
    let id = reference.id();
    let tags: Vec<_> = names
        .iter()
        .filter(|(_, other)| other.id() == id)
        .map(|(name, _)| name)
        .collect();
    rows[0]["Id"] = json!(format!("sha256:{id}"));
    rows[0]["Tags"] = json!(tags);
    Ok(rows)
}

/// The image part of `docker system df`. `containers` counts by image ID.
pub(crate) fn images(
    base: &Path,
    containers: &HashMap<String, usize>,
) -> Result<(u64, Vec<Value>)> {
    let names: Names = names(base)?;
    let mut images: BTreeMap<String, (Vec<&String>, &Reference)> = BTreeMap::new();
    for (name, reference) in &names {
        let image = images.entry(reference.id());
        image.or_insert((Vec::new(), reference)).0.push(name);
    }
    let sizes = layer_sizes(
        base,
        images.iter().map(|(id, (_, image))| (id.as_str(), *image)),
        |_| true,
        read_layer,
    )?;
    let mut rows = Vec::new();
    for (id, (tags, reference)) in &images {
        let document = reference.document(base)?;
        let (size, shared) = sizes.images[id.as_str()];
        rows.push(json!({
            "Id": format!("sha256:{id}"), "ParentId": "", "RepoTags": tags, "RepoDigests": [],
            "Created": created(&document).unwrap_or(0), "Size": size, "SharedSize": shared,
            "Labels": document["config"]["Labels"],
            "Containers": containers.get(id).copied().unwrap_or(0)
        }));
    }
    Ok((sizes.total, rows))
}

/// Count an extracted layer once per distinct image ID, regardless of tags.
struct LayerSizes<'a> {
    total: u64,
    images: HashMap<&'a str, (u64, u64)>,
}

fn layer_sizes<'a>(
    base: &Path,
    images: impl Iterator<Item = (&'a str, &'a Reference)>,
    selected: impl Fn(&str) -> bool,
    measure: impl Fn(&Path, &str) -> Result<u64>,
) -> Result<LayerSizes<'a>> {
    let mut users: HashMap<String, usize> = HashMap::new();
    let mut parts = Vec::new();
    for (id, reference) in images {
        let mut keys = keys(base, reference)?;
        keys.sort_unstable();
        keys.dedup();
        for key in &keys {
            *users.entry(key.clone()).or_default() += 1;
        }
        if selected(id) {
            parts.push((id, keys));
        }
    }
    let mut sizes = Sizes::default();
    let mut images = HashMap::new();
    for (id, keys) in parts {
        let (mut size, mut shared) = (0, 0);
        for key in &keys {
            let one = sizes.of(key, || measure(base, key))?;
            size += one;
            if users[key] > 1 {
                shared += one;
            }
        }
        images.insert(id, (size, shared));
    }
    Ok(LayerSizes {
        total: sizes.0.values().sum(),
        images,
    })
}

/// The caller holds a layer lease. All image IDs count toward sharing,
/// but only layers in the requested images need to be measured.
pub(crate) fn image_sizes<'a>(
    base: &Path,
    images: impl Iterator<Item = (&'a str, &'a super::Resolved)>,
    selected: &HashSet<&str>,
) -> Result<HashMap<&'a str, (u64, u64)>> {
    Ok(layer_sizes(
        base,
        images.map(|(id, image)| (id, &image.reference)),
        |id| selected.contains(id),
        measure_layer,
    )?
    .images)
}

/// `bolt history IMAGE`
pub(crate) fn command(base: &Path, image: &str) -> Result<i32> {
    crate::runtime::identity::enter(base)?;
    println!("{:>12}  CREATED BY", "SIZE");
    for step in history(base, image)? {
        let made = step["CreatedBy"].as_str().unwrap_or_default();
        let made = made.split_whitespace().collect::<Vec<_>>().join(" ");
        println!(
            "{:>12}  {made}",
            readable(step["Size"].as_u64().unwrap_or(0))
        );
    }
    Ok(0)
}

/// Sizes as Docker prints them.
pub(crate) fn readable(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "kB", "MB", "GB"] {
        if value < 1000.0 {
            return match unit {
                "B" => format!("{bytes}B"),
                _ => {
                    format!("{value:.3}")
                        .chars()
                        .take(4)
                        .collect::<String>()
                        .trim_end_matches('.')
                        .to_owned()
                        + unit
                }
            };
        }
        value /= 1000.0;
    }
    format!("{value:.2}TB")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_short() {
        for (bytes, expected) in [
            (0, "0B"),
            (999, "999B"),
            (1_500, "1.50kB"),
            (123_456_789, "123MB"),
            (2_000_000_000_000, "2.00TB"),
        ] {
            assert_eq!(readable(bytes), expected);
        }
    }

    #[test]
    fn times_of_every_zone_are_understood() {
        for (text, expected) in [
            ("1970-01-01T00:00:00Z", Some(0)),
            ("2000-02-29T12:00:00Z", Some(951_825_600)),
            ("2026-03-01T00:00:00.123456789Z", Some(1_772_323_200)),
            ("2026-03-01T02:30:00+02:30", Some(1_772_323_200)),
            ("0001-01-01T00:00:00Z", Some(-62_135_596_800)),
            ("2026-13-01T00:00:00Z", None),
            ("2026-03-01", None),
            ("2026-03-01T00:00:00", None),
            ("", None),
        ] {
            assert_eq!(seconds(text), expected, "{text}");
        }
    }
}

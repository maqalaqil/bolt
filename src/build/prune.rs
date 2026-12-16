//! See and remove what builds have kept for the next one.
use super::cache;
use crate::image::{find::Conflict, layers, remove, usage, valid_digest};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File},
    io,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Without a limit, builds would fill the disk. They may keep this share of
/// it, but always at least `MIN_LIMIT`.
const SHARE: u64 = 10;
const MIN_LIMIT: u64 = 2 << 30;
const CLEAN_EVERY: Duration = Duration::from_secs(24 * 3600);
/// Entries that were used within this time belong to the same build.
const SAME_BUILD: u64 = 600;
/// How long a requested cleanup waits for the end of a build.
const PATIENCE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Layer,
    Mount,
    Context,
}

#[derive(Debug)]
struct Entry {
    id: String,
    kind: Kind,
    size: u64,
    used: SystemTime,
    /// An image has the same layer, so removing this frees nothing.
    shared: bool,
    /// The files that make up this entry, without those of a layer.
    paths: Vec<PathBuf>,
}

/// What a cleanup may remove.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Limits {
    /// Also entries that images share.
    pub all: bool,
    /// Only entries that nobody has used since then.
    pub until: Option<SystemTime>,
    /// Keep the newest entries up to this size.
    pub keep: Option<u64>,
}

#[derive(Debug, Default)]
pub(crate) struct Pruned {
    pub removed: Vec<String>,
    pub space: u64,
}

fn busy() -> Conflict {
    Conflict("a pull, load or build is running, prune again when it has finished".into())
}

fn names(directory: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut names = Vec::new();
    for entry in entries {
        names.extend(entry?.file_name().into_string().ok());
    }
    names.sort_unstable();
    Ok(names)
}

fn entries(base: &Path) -> Result<Vec<Entry>> {
    let images = usage::layers(base)?;
    let mut found: BTreeMap<String, Entry> = BTreeMap::new();
    let steps = base.join("build/steps");
    for name in names(&steps)?.iter().filter(|name| valid_digest(name)) {
        let path = steps.join(name);
        let record = fs::read_to_string(&path).unwrap_or_default();
        let id = record.lines().next().unwrap_or_default().to_owned();
        let used = fs::metadata(&path)?.modified()?;
        // Several steps can have the same result.
        let entry = found.entry(id.clone()).or_insert_with(|| Entry {
            shared: images.contains(&id),
            id,
            kind: Kind::Layer,
            size: 0,
            used,
            paths: Vec::new(),
        });
        entry.used = entry.used.max(used);
        entry.paths.push(path);
    }
    for entry in found.values_mut() {
        if valid_digest(&entry.id) {
            entry.size = usage::layer(base, &entry.id)?;
        }
    }
    let mut entries: Vec<_> = found.into_values().collect();
    for (directory, kind) in [("caches", Kind::Mount), ("contexts", Kind::Context)] {
        let directory = base.join("build").join(directory);
        for id in names(&directory)? {
            let path = directory.join(&id);
            entries.push(Entry {
                id,
                kind,
                size: usage::space(&path)?,
                used: fs::metadata(&path)?.modified()?,
                shared: false,
                paths: vec![path],
            });
        }
    }
    Ok(entries)
}

/// Choose the entries to remove, the ones that were used last at the end.
fn select(mut entries: Vec<Entry>, limits: &Limits) -> Vec<Entry> {
    entries.retain(|entry| limits.all || !entry.shared);
    let seconds = |entry: &Entry| entry.used.duration_since(UNIX_EPOCH).unwrap_or_default();
    // Later steps of a build are useless without the earlier ones, which
    // were used first. So within one build, start with the last step.
    entries.sort_by_key(|entry| {
        let used = seconds(entry);
        (used.as_secs() / SAME_BUILD, std::cmp::Reverse(used))
    });
    let size = |entry: &Entry| if entry.shared { 0 } else { entry.size };
    let mut total: u64 = entries.iter().map(size).sum();
    entries.retain(|entry| {
        let old = limits.until.is_none_or(|until| entry.used <= until);
        let remove = old && limits.keep.is_none_or(|keep| total > keep);
        if remove {
            total -= size(entry);
        }
        remove
    });
    entries
}

/// Remove a directory that only its lock protects. False while it is in use.
fn remove_directory(path: &Path) -> Result<bool> {
    let directory = match File::open(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        directory => directory?,
    };
    // SAFETY: a live descriptor and integer flags.
    if unsafe { libc::flock(directory.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } < 0 {
        return Ok(false);
    }
    fs::remove_dir_all(path).with_context(|| format!("removing {path:?}"))?;
    Ok(true)
}

/// Try again until nobody uses the store, or until the time is over. The last
/// build still writes its files to the disk for a moment.
fn alone<T>(wait: Duration, mut action: impl FnMut() -> Result<T>) -> Result<T> {
    let deadline = Instant::now() + wait;
    loop {
        match action() {
            Err(error) if error.is::<Conflict>() && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            result => return result,
        }
    }
}

/// Waits a moment for builds that are ending. The caller has entered the
/// identity mapping of the store.
pub(crate) fn prune(base: &Path, limits: &Limits) -> Result<Pruned> {
    prune_within(base, limits, PATIENCE)
}

fn prune_within(base: &Path, limits: &Limits, wait: Duration) -> Result<Pruned> {
    let mut pruned = Pruned::default();
    {
        let _alone = alone(wait, || Ok(layers::exclusive(base)?.ok_or_else(busy)?))?;
        for entry in select(entries(base)?, limits) {
            if entry.kind == Kind::Layer {
                for record in &entry.paths {
                    fs::remove_file(record)?;
                }
                // A damaged record has no layer.
                if valid_digest(&entry.id) {
                    layers::unpin(base, &cache::pin_name(&entry.id))?;
                }
            } else if remove_directory(&entry.paths[0])? {
                pruned.space += entry.size;
            } else {
                continue;
            }
            pruned.removed.push(entry.id);
        }
    }
    if pruned.removed.is_empty() {
        return Ok(pruned);
    }
    // Layers go with the files of removed images. Another process may have
    // begun to use the store, then a later removal does this.
    match alone(wait, || remove::prune(base, None)) {
        Ok(files) => pruned.space += files.space,
        Err(error) if error.is::<Conflict>() => {}
        Err(error) => return Err(error),
    }
    Ok(pruned)
}

/// Keep the cache below its limit. Once a day is enough for that.
pub(crate) fn clean(base: &Path) -> Result<()> {
    let marker = base.join("build/cleaned");
    let last = fs::metadata(&marker).and_then(|meta| meta.modified()).ok();
    if last.is_some_and(|last| last.elapsed().is_ok_and(|age| age < CLEAN_EVERY)) {
        return Ok(());
    }
    fs::write(&marker, "")?;
    let limits = Limits {
        all: true,
        until: None,
        keep: Some((disk(base)? / SHARE).max(MIN_LIMIT)),
    };
    match prune_within(base, &limits, Duration::ZERO) {
        // Try again after the next build.
        Err(error) if error.is::<Conflict>() => Ok(fs::remove_file(marker)?),
        result => result.map(drop),
    }
}

fn disk(base: &Path) -> Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(base.as_os_str().as_bytes())?;
    // SAFETY: plain data, filled by the call below.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a live path and buffer.
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } < 0 {
        return Err(io::Error::last_os_error()).context("measuring the disk");
    }
    Ok(stat.f_blocks as u64 * stat.f_frsize as u64)
}

/// The entries in the form of Docker's disk usage report.
pub(crate) fn report(base: &Path) -> Result<Vec<Value>> {
    let time = |at: SystemTime| {
        let at = at.duration_since(UNIX_EPOCH).unwrap_or_default();
        cache::timestamp(at.as_secs(), at.subsec_nanos())
    };
    let describe = |entry: Entry| {
        let (kind, description) = match entry.kind {
            Kind::Layer => ("regular", "result of a build step"),
            Kind::Mount => ("exec.cachemount", "cache mount of RUN steps"),
            Kind::Context => ("source.local", "files of a build context"),
        };
        json!({
            "ID": entry.id, "Type": kind, "Description": description, "InUse": false,
            "Shared": entry.shared, "Size": entry.size, "CreatedAt": time(entry.used),
            "LastUsedAt": time(entry.used), "UsageCount": 1
        })
    };
    Ok(entries(base)?.into_iter().map(describe).collect())
}

/// `10GB`, `512m` or a number of bytes. Units are powers of 1024, as Docker
/// reads them.
pub(crate) fn size(text: &str) -> Result<u64> {
    let invalid = || format!("invalid size {text:?}");
    let lower = text.trim().to_ascii_lowercase();
    let end = lower
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(lower.len());
    let (number, unit) = lower.split_at(end);
    let power = match unit.trim().trim_end_matches('b').trim_end_matches('i') {
        "" => 0,
        "k" => 1,
        "m" => 2,
        "g" => 3,
        "t" => 4,
        _ => bail!(invalid()),
    };
    let number: f64 = number.parse().with_context(invalid)?;
    Ok((number * 1024f64.powi(power)) as u64)
}

const USAGE: &str =
    "usage: bolt builder du | prune [-a] [--filter until=AGE] [--max-used-space SIZE]";

fn limits(args: &[&str]) -> Result<Limits> {
    let mut limits = Limits::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (*arg, None),
        };
        let mut value = || inline.or_else(|| args.next().copied()).context(USAGE);
        match flag {
            "-a" | "--all" => limits.all = true,
            // Nothing asks for a confirmation.
            "-f" | "--force" => {}
            "--filter" => {
                let value = value()?;
                let age = value.strip_prefix("until=").context(USAGE)?;
                limits.until = Some(crate::api::prune::moment(age, SystemTime::now())?);
            }
            "--keep-storage" | "--max-used-space" | "--reserved-space" => {
                limits.keep = Some(size(value()?)?);
            }
            _ => bail!("{USAGE}"),
        }
    }
    Ok(limits)
}

/// `bolt builder du` and `bolt builder prune`.
pub(crate) fn command(base: &Path, args: Vec<OsString>) -> Result<i32> {
    let args = args
        .iter()
        .map(|arg| arg.to_str().context("expected UTF-8 arguments"))
        .collect::<Result<Vec<_>>>()?;
    let (command, rest) = args.split_first().context(USAGE)?;
    let limits = match *command {
        "du" => {
            ensure!(rest.is_empty(), "{USAGE}");
            None
        }
        "prune" => Some(limits(rest)?),
        _ => bail!("{USAGE}"),
    };
    crate::runtime::identity::enter(base)?;
    let Some(limits) = limits else {
        return list(base);
    };
    let pruned = prune(base, &limits)?;
    for id in &pruned.removed {
        println!("{id}");
    }
    println!("Total reclaimed space: {}", usage::readable(pruned.space));
    Ok(0)
}

fn list(base: &Path) -> Result<i32> {
    let (mut total, mut reclaimable) = (0, 0);
    println!(
        "{:<16}{:<18}{:<10}{:<10}LAST USED",
        "ID", "TYPE", "SIZE", "SHARED"
    );
    for one in report(base)? {
        let text = |key: &str| one[key].as_str().unwrap_or_default().to_owned();
        let size = one["Size"].as_u64().unwrap_or_default();
        let shared = one["Shared"] == true;
        total += size;
        reclaimable += if shared { 0 } else { size };
        println!(
            "{:<16.12}{:<18}{:<10}{:<10}{:.19}Z",
            text("ID"),
            text("Type"),
            usage::readable(size),
            shared,
            text("LastUsedAt")
        );
    }
    println!("Reclaimable: {}", usage::readable(reclaimable));
    println!("Total:       {}", usage::readable(total));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, used: u64, size: u64, shared: bool) -> Entry {
        Entry {
            id: id.into(),
            kind: Kind::Layer,
            size,
            used: UNIX_EPOCH + Duration::from_secs(used),
            shared,
            paths: Vec::new(),
        }
    }

    #[test]
    fn old_builds_go_first_and_each_one_from_its_end() {
        let day = 86_400;
        let entries = || {
            vec![
                entry("new-1", 2 * day, 10, false),
                entry("new-2", 2 * day + 1, 10, false),
                entry("old-1", day, 10, false),
                entry("old-2", day + 1, 10, false),
                entry("image", 0, 50, true),
            ]
        };
        let chosen = |limits: Limits| -> Vec<String> {
            let chosen = select(entries(), &limits);
            chosen.into_iter().map(|entry| entry.id).collect()
        };
        let limits = Limits::default();
        assert_eq!(chosen(limits.clone()), ["old-2", "old-1", "new-2", "new-1"]);
        let keep = |keep| Limits {
            keep: Some(keep),
            ..Limits::default()
        };
        assert_eq!(chosen(keep(40)), [""; 0]);
        assert_eq!(chosen(keep(25)), ["old-2", "old-1"]);
        let until = Limits {
            until: Some(UNIX_EPOCH + Duration::from_secs(day)),
            all: true,
            ..limits
        };
        assert_eq!(chosen(until), ["image", "old-1"]);
    }

    #[test]
    fn options_are_read_as_docker_reads_them() {
        assert_eq!(size("1.5k").unwrap(), 1536);
        assert_eq!(size("10GB").unwrap(), 10 << 30);
        assert_eq!(size("2GiB").unwrap(), 2 << 30);
        assert_eq!(size("7").unwrap(), 7);
        assert!(size("x").is_err() && size("1x").is_err() && size("").is_err());
        let parsed = limits(&["-af", "x"]);
        assert!(parsed.is_err());
        let parsed = limits(&["--all", "-f", "--keep-storage=1m"]).unwrap();
        assert!(parsed.all && parsed.keep == Some(1 << 20) && parsed.until.is_none());
        assert!(limits(&["--filter", "until=1h"]).unwrap().until.is_some());
        assert!(limits(&["--filter", "label=x"]).is_err());
    }
}

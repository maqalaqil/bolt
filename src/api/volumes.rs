//! The Docker client and Bolt CLI share the same local directories and leases.
use super::{
    boolean, error,
    filters::{decode_query_value, values, Pattern, UniqueMap},
    labels, query_args, Http, Reply, State,
};
use crate::mounts;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, io, path::Path};

// Bound the directory scan and work done in one turn of the API event loop.
// Larger stores remain accessible by name or through the Bolt CLI.
const MAX_LIST: usize = 1024;
// Responses can remain buffered for slow clients. Charge the exact encoded
// size (including JSON escapes) before retaining each matching row.
const MAX_RESPONSE: usize = 1024 * 1024;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
struct Create {
    name: String,
    driver: Option<String>,
    driver_opts: Option<UniqueMap<String>>,
    labels: Option<UniqueMap<String>>,
}

impl Create {
    fn parse(body: &[u8]) -> Result<(String, mounts::Declared)> {
        ensure!(
            body.trim_ascii_start().starts_with(b"{"),
            "expected volume options object"
        );
        let request: Self = serde_json::from_slice(body)?;
        ensure!(
            matches!(request.driver.as_deref(), None | Some("" | "local")),
            "only the local volume driver is supported"
        );
        let options = request.driver_opts.map(|opts| opts.0).unwrap_or_default();
        labels::validate(&options).context("invalid volume options")?;
        mounts::driver::validate(&options)?;
        let generated = request.name.is_empty();
        let mut map = request.labels;
        if generated {
            map.get_or_insert_with(|| UniqueMap(BTreeMap::new()))
                .0
                .insert(mounts::ANONYMOUS.into(), String::new());
        }
        let labels = labels::Labels::from_map(map)?.map().clone();
        let declared = mounts::Declared { labels, options };
        if generated {
            return Ok((mounts::generated_name()?, declared));
        }
        mounts::validate_name(&request.name)?;
        Ok((request.name, declared))
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Filters {
    #[serde(deserialize_with = "values")]
    name: Vec<String>,
    #[serde(deserialize_with = "values")]
    driver: Vec<String>,
    #[serde(deserialize_with = "values")]
    dangling: Vec<String>,
    label: labels::Filter,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PruneFilters {
    #[serde(deserialize_with = "values")]
    all: Vec<String>,
    label: labels::Filter,
    #[serde(rename = "label!")]
    exclude: labels::Filter,
}

fn parse_filters<T: Default + serde::de::DeserializeOwned>(query: &str) -> Result<T> {
    let mut args = query_args(query)?;
    let filters = args.remove("filters");
    ensure!(args.is_empty(), "unsupported volume query option");
    let Some(value) = filters else {
        return Ok(T::default());
    };
    let raw = decode_query_value(value)?;
    ensure!(
        raw.trim_start().starts_with('{'),
        "expected volume filters object"
    );
    Ok(serde_json::from_str(&raw)?)
}

pub(super) fn list(base: &Path, query: &str) -> Result<Reply> {
    let filters: Filters = parse_filters(query)?;
    let patterns = filters
        .name
        .into_iter()
        .map(Pattern::parse)
        .collect::<Result<Vec<_>>>()?;
    let dangling = match filters.dangling.as_slice() {
        [] => None,
        [value] => Some(boolean(Some(value))?),
        _ => anyhow::bail!("expected one dangling filter"),
    };
    let mut volumes = Vec::new();
    let mut remaining = MAX_RESPONSE - br#"{"Volumes":[],"Warnings":[]}"#.len();
    let mut encoded = Vec::new();
    if filters.driver.is_empty() || filters.driver.iter().any(|name| name == "local") {
        let names = match mounts::volume_names(base, MAX_LIST) {
            Ok(names) => names,
            Err(_) => return Ok(error(500, "could not list local volumes (limit 1024)")),
        };
        for name in names {
            if !patterns.is_empty() && !patterns.iter().any(|p| p.matches(&name)) {
                continue;
            }
            if let Some(unused) = dangling {
                match mounts::volume_in_use(base, &name) {
                    Ok(used) if used == unused => continue,
                    Ok(_) => (),
                    Err(e) if kind(&e) == Some(io::ErrorKind::NotFound) => continue,
                    Err(e) => return Ok(failure(&e)),
                }
            }
            match mounts::volume_info(base, &name, None) {
                Ok((info, _)) if filters.label.matches(&info.labels) => {
                    encoded.clear();
                    serde_json::to_writer(&mut encoded, &info)?;
                    let row = encoded.len() + usize::from(!volumes.is_empty());
                    let Some(left) = remaining.checked_sub(row) else {
                        return Ok(error(500, "volume list exceeds 1 MiB, narrow the filters"));
                    };
                    remaining = left;
                    volumes.push(info);
                }
                Ok(_) => continue,
                // A concurrent CLI removal can win between enumeration and open.
                Err(e) if kind(&e) == Some(io::ErrorKind::NotFound) => continue,
                Err(e) => return Ok(failure(&e)),
            }
        }
    }
    Ok(Http(200, json!({"Volumes":volumes,"Warnings":[]})))
}

fn kind(error: &anyhow::Error) -> Option<io::ErrorKind> {
    error.downcast_ref::<io::Error>().map(io::Error::kind)
}

fn failure(e: &anyhow::Error) -> Reply {
    match kind(e) {
        Some(io::ErrorKind::NotFound) => error(404, "no such volume"),
        Some(io::ErrorKind::WouldBlock) => error(409, "volume is in use"),
        Some(io::ErrorKind::InvalidInput | io::ErrorKind::NotADirectory) => {
            error(409, "expected a real volume directory")
        }
        _ => error(500, "local volume operation failed"),
    }
}

/// The message of Docker for a volume that the client named.
fn named_failure(name: &str, e: &anyhow::Error) -> Reply {
    match kind(e) {
        Some(io::ErrorKind::NotFound) => error(404, &format!("get {name}: no such volume")),
        _ => failure(e),
    }
}

impl State {
    /// The record is gone and with it the leases of its volumes.
    pub(super) fn remove_anonymous(&mut self, base: &Path, entries: &[mounts::Mount]) {
        for entry in entries.iter().filter(|entry| entry.anonymous()) {
            match mounts::remove_volume(base, entry.source()) {
                Ok(removed) => self.volume_removed(entry.source(), removed),
                // Another container may use it, or a client removed it.
                Err(e) if matches!(failure(&e), Http(404 | 409, _)) => (),
                Err(e) => eprintln!("bolt: removing an anonymous volume: {e:#}"),
            }
        }
    }

    fn volume_removed(&mut self, name: &str, removed: mounts::Removed) {
        self.events.volume(name, "destroy");
        if let mounts::Removed::Files(item) = removed {
            self.purges.discard(item);
        }
    }

    fn prune_volumes(&mut self, base: &Path, query: &str) -> Result<Reply> {
        let filters: PruneFilters = parse_filters(query)?;
        let all = match filters.all.as_slice() {
            [] => false,
            [value] => boolean(Some(value))?,
            _ => anyhow::bail!("expected one all filter"),
        };
        let (mut deleted, mut files) = (Vec::new(), Vec::new());
        let names = match mounts::volume_names(base, MAX_LIST) {
            Ok(names) => names,
            Err(_) => return Ok(error(500, "could not list local volumes (limit 1024)")),
        };
        for name in names {
            match mounts::remove_volume_if(base, &name, |labels| {
                (all || labels.contains_key(mounts::ANONYMOUS))
                    && filters.label.matches(labels)
                    && (filters.exclude.is_empty() || !filters.exclude.matches(labels))
            }) {
                Ok(Some(removed)) => {
                    self.events.volume(&name, "destroy");
                    deleted.push(name);
                    if let mounts::Removed::Files(item) = removed {
                        files.push(item);
                    }
                }
                Ok(None) => (),
                Err(e) => match kind(&e) {
                    Some(io::ErrorKind::WouldBlock | io::ErrorKind::NotFound) => (),
                    _ => {
                        for item in files {
                            self.purges.discard(item);
                        }
                        return Ok(error(
                            500,
                            "volume prune interrupted, check remaining volumes",
                        ));
                    }
                },
            }
        }
        Ok(self.purges.report(base, deleted, &files))
    }

    pub(super) fn volume_request(
        &mut self,
        base: &Path,
        method: &str,
        path: &str,
        query: &str,
        body: &[u8],
    ) -> Result<Reply> {
        if (method, path) == ("POST", "volumes/create") {
            ensure!(query.is_empty(), "unsupported volume create option");
            let (name, declared) = Create::parse(body)?;
            return Ok(match mounts::volume_info(base, &name, Some(&declared)) {
                Ok((info, created)) => {
                    if created {
                        self.events.volume(&name, "create");
                    }
                    Http(201, json!(info))
                }
                Err(e) => failure(&e),
            });
        }
        ensure!(body.is_empty(), "unexpected volume request body");
        if (method, path) == ("POST", "volumes/prune") {
            return self.prune_volumes(base, query);
        }
        if (method, path) == ("GET", "volumes") {
            return list(base, query);
        }
        let name = path
            .strip_prefix("volumes/")
            .context("expected volume name")?;
        mounts::validate_name(name)?;
        match method {
            "GET" => {
                ensure!(query.is_empty(), "unsupported volume inspect option");
                Ok(match mounts::volume_info(base, name, None) {
                    Ok((info, _)) => Http(200, json!(info)),
                    Err(e) => named_failure(name, &e),
                })
            }
            "DELETE" => {
                let mut args = query_args(query)?;
                let force = boolean(args.remove("force"))?;
                ensure!(args.is_empty(), "unsupported volume removal option");
                // All registered containers (including stopped ones) retain
                // shared leases. Force tolerates a missing volume only. It
                // never bypasses a lease.
                Ok(match mounts::remove_volume(base, name) {
                    Ok(removed) => {
                        self.volume_removed(name, removed);
                        Http(204, Value::Null)
                    }
                    Err(e) if force && kind(&e) == Some(io::ErrorKind::NotFound) => {
                        Http(204, Value::Null)
                    }
                    Err(e) => named_failure(name, &e),
                })
            }
            _ => Ok(error(404, "unsupported volume operation")),
        }
    }
}

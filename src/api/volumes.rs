//! The Docker client and Bolt CLI share the same local directories and leases.
use super::{
    boolean, error,
    filters::{decode_query_value, values, Pattern},
    query_args, Http, Reply, State,
};
use crate::mounts;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs::File,
    io::{self, Read},
    path::Path,
};

// Bound the directory scan and work done in one turn of the API event loop.
// Larger stores remain accessible by name or through the Bolt CLI.
const MAX_LIST: usize = 1024;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
struct Create {
    name: String,
    driver: String,
    driver_opts: Option<BTreeMap<String, String>>,
    labels: Option<BTreeMap<String, String>>,
}

impl Create {
    fn parse(body: &[u8]) -> Result<String> {
        ensure!(
            body.trim_ascii_start().starts_with(b"{"),
            "expected volume options object"
        );
        let request: Self = serde_json::from_slice(body)?;
        ensure!(
            matches!(request.driver.as_str(), "" | "local"),
            "only the local volume driver is supported"
        );
        ensure!(
            request.driver_opts.is_none_or(|opts| opts.is_empty()),
            "volume driver options are unsupported"
        );
        ensure!(
            request.labels.is_none_or(|labels| labels.is_empty()),
            "volume labels are unsupported"
        );
        if request.name.is_empty() {
            let mut bytes = [0u8; 32];
            File::open("/dev/urandom")?.read_exact(&mut bytes)?;
            // Generated names have the same storage and removal rules as
            // explicit names. They are not tied to any container's lifetime.
            let mut name = String::with_capacity(64);
            for byte in bytes {
                write!(name, "{byte:02x}")?;
            }
            return Ok(name);
        }
        mounts::validate_name(&request.name)?;
        Ok(request.name)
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
}

fn list(base: &Path, query: &str) -> Result<Reply> {
    let mut args = query_args(query)?;
    let filters: Filters = match args.remove("filters") {
        Some(value) => {
            let raw = decode_query_value(value)?;
            ensure!(
                raw.trim_start().starts_with('{'),
                "expected volume filters object"
            );
            serde_json::from_str(&raw)?
        }
        None => Filters::default(),
    };
    ensure!(args.is_empty(), "unsupported volume list option");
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
            match mounts::volume_info(base, &name, false) {
                Ok((info, _)) => volumes.push(info),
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
        Some(io::ErrorKind::DirectoryNotEmpty) => error(409, "only empty volumes can be removed"),
        Some(io::ErrorKind::InvalidInput | io::ErrorKind::NotADirectory) => {
            error(409, "expected a real volume directory")
        }
        _ => error(500, "local volume operation failed"),
    }
}

impl State {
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
            let name = Create::parse(body)?;
            return Ok(match mounts::volume_info(base, &name, true) {
                Ok((info, created)) => {
                    if created {
                        self.events.volume(&name, "create");
                    }
                    Http(201, info)
                }
                Err(e) => failure(&e),
            });
        }
        ensure!(body.is_empty(), "unexpected volume request body");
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
                Ok(match mounts::volume_info(base, name, false) {
                    Ok((info, _)) => Http(200, info),
                    Err(e) => failure(&e),
                })
            }
            "DELETE" => {
                let mut args = query_args(query)?;
                let force = boolean(args.remove("force"))?;
                ensure!(args.is_empty(), "unsupported volume removal option");
                // All registered containers (including stopped ones) retain
                // shared leases. Force tolerates a missing volume only. It
                // never bypasses a lease or recursively deletes volume data.
                Ok(match mounts::remove_volume(base, name) {
                    Ok(()) => {
                        self.events.volume(name, "destroy");
                        Http(204, Value::Null)
                    }
                    Err(e) if force && kind(&e) == Some(io::ErrorKind::NotFound) => {
                        Http(204, Value::Null)
                    }
                    Err(e) => failure(&e),
                })
            }
            _ => Ok(error(404, "unsupported volume operation")),
        }
    }
}

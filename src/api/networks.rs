//! Read-only Docker discovery for the daemon's two built-in modes. Each job
//! still owns a separate network namespace, even when the mode is the same.
use super::{
    boolean, error,
    filters::{decode_query_value, values},
    is_id_prefix, labels, query_args, Container, Http, Reply, State,
};
use anyhow::{ensure, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const MODES: [&str; 2] = ["none", "bolt-loopback"];

fn network_id(mode: &str) -> String {
    format!("{:x}", Sha256::digest(format!("bolt:network:{mode}")))
}

pub(super) fn matches_network(mode: &str, key: &str) -> bool {
    mode == key || (is_id_prefix(key) && network_id(mode).starts_with(key))
}

fn driver(mode: &str) -> &str {
    if mode == "none" {
        "null"
    } else {
        mode
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Filters {
    #[serde(deserialize_with = "values")]
    name: Vec<String>,
    #[serde(deserialize_with = "values")]
    id: Vec<String>,
    #[serde(deserialize_with = "values")]
    driver: Vec<String>,
    #[serde(deserialize_with = "values")]
    scope: Vec<String>,
    #[serde(rename = "type", deserialize_with = "values")]
    kind: Vec<String>,
    label: labels::Filter,
}

fn literal(pattern: &str) -> &str {
    let name = pattern.strip_prefix('^').unwrap_or(pattern);
    name.strip_suffix('$').unwrap_or(name)
}

impl Filters {
    fn parse(query: &str) -> Result<Self> {
        let mut args = query_args(query)?;
        let filters: Self = if let Some(encoded) = args.remove("filters") {
            let raw = decode_query_value(encoded)?;
            ensure!(
                raw.trim_start().starts_with('{'),
                "expected network filters object"
            );
            serde_json::from_str(&raw)?
        } else {
            Self::default()
        };
        ensure!(args.is_empty(), "unsupported network list option");
        for pattern in &filters.name {
            ensure!(
                crate::mounts::validate_name(literal(pattern)).is_ok(),
                "expected a network name with optional anchors"
            );
        }
        for id in &filters.id {
            ensure!(
                (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid network ID filter"
            );
        }
        for value in filters.driver.iter().chain(&filters.scope) {
            ensure!(
                crate::mounts::validate_name(value).is_ok(),
                "invalid network driver or scope"
            );
        }
        for kind in &filters.kind {
            ensure!(
                matches!(kind.as_str(), "builtin" | "custom"),
                "invalid network type"
            );
        }
        Ok(filters)
    }

    fn matches(&self, mode: &str) -> bool {
        let accepts =
            |values: &[String], name: &str| values.is_empty() || values.iter().any(|s| s == name);
        self.label.is_empty()
            && accepts(&self.kind, "builtin")
            && accepts(&self.scope, "local")
            && accepts(&self.driver, driver(mode))
            && (self.id.is_empty()
                || self
                    .id
                    .iter()
                    .any(|s| network_id(mode).starts_with(&s.to_ascii_lowercase())))
            && (self.name.is_empty()
                || self.name.iter().any(|s| {
                    let part = literal(s);
                    match (s.starts_with('^'), s.ends_with('$')) {
                        (true, true) => mode == part,
                        (true, false) => mode.starts_with(part),
                        (false, true) => mode.ends_with(part),
                        _ => mode.contains(part),
                    }
                }))
    }
}

impl Container {
    fn endpoint(&self, id: &str) -> Option<String> {
        (self.child.is_some() && self.exit.get().is_none())
            .then(|| format!("{:x}", Sha256::digest(format!("bolt:endpoint:{id}"))))
    }

    pub(super) fn network_settings(&self, id: &str) -> Value {
        let mode = self.network_mode();
        json!({(mode): {
            "NetworkID": network_id(mode),
            "EndpointID": self.endpoint(id).unwrap_or_default(),
            "IPAddress": "", "Gateway": "", "MacAddress": ""
        }})
    }
}

impl State {
    fn network_record(&self, mode: &str) -> Value {
        let mut endpoints = serde_json::Map::new();
        for (id, c) in &self.jobs {
            if c.network_mode() == mode {
                if let Some(endpoint) = c.endpoint(id) {
                    endpoints.insert(
                        id.clone(),
                        json!({
                            "Name": c.name(id).trim_start_matches('/'), "EndpointID": endpoint,
                            "MacAddress": "", "IPv4Address": "", "IPv6Address": ""
                        }),
                    );
                }
            }
        }
        json!({
            "Name": mode, "Id": network_id(mode), "Driver": driver(mode),
            "Scope": "local", "Internal": true, "Attachable": false,
            "Ingress": false, "EnableIPv6": false, "IPAM": {"Driver":"null","Config":[]},
            "Containers": endpoints, "Options": {}, "Labels": {}
        })
    }

    pub(super) fn network_list(&self, query: &str) -> Result<Reply> {
        let filters = Filters::parse(query)?;
        let rows = MODES
            .into_iter()
            .filter(|mode| filters.matches(mode))
            .map(|mode| self.network_record(mode))
            .collect();
        Ok(Http(200, Value::Array(rows)))
    }

    pub(super) fn network_inspect(&self, key: &str, query: &str) -> Result<Reply> {
        let mut args = query_args(query)?;
        // Built-ins have no extra peer or service discovery data in verbose mode.
        boolean(args.remove("verbose"))?;
        let scope = args.remove("scope").unwrap_or("local");
        ensure!(args.is_empty(), "unsupported network inspect option");
        ensure!(
            crate::mounts::validate_name(key).is_ok(),
            "invalid network name or ID"
        );
        ensure!(
            matches!(scope, "local" | "global" | "swarm"),
            "invalid network scope"
        );
        if scope == "local" {
            if let Some(mode) = MODES.into_iter().find(|mode| matches_network(mode, key)) {
                return Ok(Http(200, self.network_record(mode)));
            }
        }
        Ok(error(404, "network not found"))
    }
}

//! Bounded Docker list filters. Parse once per request, before scanning jobs.
use crate::network::ports::{self, Assigned, Protocol};
use anyhow::{ensure, Context, Result};
use serde::{de, Deserialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    marker::PhantomData,
    ops::RangeInclusive,
    path::Path,
};

// Docker filter sets and container labels are both bounded string-keyed
// objects. A normal map deserializer silently overwrites earlier keys.
pub(super) struct UniqueMap<V>(pub(super) BTreeMap<String, V>);

impl<'de, V: Deserialize<'de>> Deserialize<'de> for UniqueMap<V> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Entries<V>(PhantomData<V>);
        impl<'de, V: Deserialize<'de>> de::Visitor<'de> for Entries<V> {
            type Value = UniqueMap<V>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with up to 64 unique keys")
            }

            fn visit_map<M: de::MapAccess<'de>>(
                self,
                mut input: M,
            ) -> Result<Self::Value, M::Error> {
                let mut map = BTreeMap::new();
                while let Some((key, value)) = input.next_entry()? {
                    if map.len() == 64 {
                        return Err(de::Error::custom("expected at most 64 keys"));
                    }
                    if map.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate key"));
                    }
                }
                Ok(UniqueMap(map))
            }
        }
        d.deserialize_map(Entries(PhantomData))
    }
}

// Split the query on delimiters first. Never interpret a decoded byte as
// another escape or as a second query parameter.
pub(super) fn decode_query_value(encoded: &str) -> Result<String> {
    let mut bytes = encoded.bytes();
    let mut decoded = Vec::with_capacity(encoded.len());
    while let Some(byte) = bytes.next() {
        decoded.push(match byte {
            b'+' => b' ',
            b'%' => {
                let mut hex = || {
                    bytes
                        .next()
                        .and_then(|v| char::from(v).to_digit(16))
                        .context("invalid query escape")
                };
                (hex()? * 16 + hex()?) as u8
            }
            _ => byte,
        });
    }
    Ok(String::from_utf8(decoded)?)
}

// Docker CLI sends sets, and other clients can send arrays.
#[derive(Deserialize)]
#[serde(untagged)]
enum Values {
    Set(UniqueMap<bool>),
    Array(Vec<String>),
}

pub(super) fn values<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    use serde::de::Error;
    let items = match Values::deserialize(d)? {
        Values::Array(items) => items,
        Values::Set(UniqueMap(set)) if set.values().all(|&enabled| enabled) => {
            set.into_keys().collect()
        }
        _ => return Err(D::Error::custom("expected true for each filter value")),
    };
    if !(1..=64).contains(&items.len()) {
        return Err(D::Error::custom("expected 1 to 64 filter values"));
    }
    Ok(items)
}

// A creation-order boundary identifies one record, never a name pattern.
fn boundary<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let items = values(d)?;
    let [value] = items.as_slice() else {
        return Err(de::Error::custom("expected one container name or ID"));
    };
    let name = value.strip_prefix('/').unwrap_or(value);
    crate::mounts::validate_name(name)
        .map_err(|_| de::Error::custom("invalid container name or ID"))?;
    Ok(Some(name.to_owned()))
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Query {
    label: super::labels::Filter,
    #[serde(deserialize_with = "boundary")]
    before: Option<String>,
    #[serde(deserialize_with = "boundary")]
    since: Option<String>,
    #[serde(deserialize_with = "values")]
    exited: Vec<String>,
    #[serde(deserialize_with = "values")]
    name: Vec<String>,
    #[serde(deserialize_with = "values")]
    id: Vec<String>,
    #[serde(deserialize_with = "values")]
    status: Vec<String>,
    #[serde(deserialize_with = "values")]
    health: Vec<String>,
    #[serde(deserialize_with = "values")]
    volume: Vec<String>,
    #[serde(deserialize_with = "values")]
    ancestor: Vec<String>,
    #[serde(deserialize_with = "values")]
    network: Vec<String>,
    #[serde(deserialize_with = "values")]
    publish: Vec<String>,
    #[serde(deserialize_with = "values")]
    expose: Vec<String>,
}

// Only fixed-width ASCII expressions. No backtracking or repetition.
pub(super) struct Pattern {
    start: bool,
    end: bool,
    bytes: Vec<u8>, // NUL denotes any single byte. Names and IDs never contain NUL.
}

impl Pattern {
    pub(super) fn parse(value: String) -> Result<Self> {
        let start = value.starts_with('^');
        let end = value.ends_with('$');
        let value = value.strip_prefix('^').unwrap_or(&value);
        let mut input = value.strip_suffix('$').unwrap_or(value).bytes();
        let mut bytes = Vec::new();
        while let Some(byte) = input.next() {
            bytes.push(match byte {
                b'.' => 0,
                b'\\' if input.next() == Some(b'.') => b'.',
                b'/' | b'_' | b'-' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' => byte,
                _ => anyhow::bail!("unsupported list filter expression"),
            });
        }
        ensure!((1..=129).contains(&bytes.len()), "invalid filter length");
        Ok(Self { start, end, bytes })
    }

    pub(super) fn matches(&self, text: &str) -> bool {
        let n = self.bytes.len();
        text.as_bytes().windows(n).enumerate().any(|(i, window)| {
            (!self.start || i == 0)
                && (!self.end || i + n == text.len())
                && self
                    .bytes
                    .iter()
                    .zip(window)
                    .all(|(&p, &b)| p == 0 || p == b)
        })
    }
}

fn image_prefix(value: &str) -> bool {
    (12..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

// Keep ranges compact, even for a request spanning every TCP port.
fn port_range(value: &str) -> Result<Ports> {
    let ((low, high), protocol) = ports::services(value)?;
    Ok((low..=high, protocol))
}

type Ports = (RangeInclusive<u16>, Protocol);

fn listed(ports: &[Ports], port: u16, protocol: Protocol) -> bool {
    ports
        .iter()
        .any(|(range, kind)| *kind == protocol && range.contains(&port))
}

#[derive(Default)]
pub(super) struct Filters {
    pub(super) before: Option<String>,
    pub(super) since: Option<String>,
    exit_codes: Vec<i64>,
    labels: super::labels::Filter,
    names: Vec<Pattern>,
    ids: Vec<Pattern>,
    states: Vec<String>,
    health: Vec<String>,
    volumes: Vec<String>,
    ancestors: Vec<String>,
    networks: Vec<String>,
    published: Vec<Ports>,
    exposed: Vec<Ports>,
}

impl Filters {
    pub(super) fn parse(encoded: Option<&str>) -> Result<Self> {
        let Some(encoded) = encoded else {
            return Ok(Self::default());
        };
        let raw = decode_query_value(encoded)?;
        // Serde struct deserialization also accepts positional arrays.
        ensure!(raw.trim_start().starts_with('{'), "expected filters object");
        let query: Query = serde_json::from_str(&raw)?;
        for value in &query.ancestor {
            crate::image::name::validate(value)?;
        }
        for value in &query.network {
            crate::mounts::validate_name(value).context("invalid network filter")?;
        }
        for value in &query.volume {
            ensure!(
                !value.is_empty() && !value.contains('\0'),
                "invalid volume filter"
            );
        }
        for state in &query.status {
            ensure!(
                matches!(
                    state.as_str(),
                    "created"
                        | "running"
                        | "paused"
                        | "restarting"
                        | "exited"
                        | "removing"
                        | "dead"
                ),
                "unknown container status"
            );
        }
        for value in &query.health {
            ensure!(
                matches!(value.as_str(), "none" | "starting" | "healthy" | "unhealthy"),
                "invalid value for health ({value}): must be one of none, starting, healthy, unhealthy"
            );
        }
        Ok(Self {
            before: query.before,
            since: query.since,
            exit_codes: query
                .exited
                .iter()
                .map(|value| value.parse().context("invalid exited filter"))
                .collect::<Result<_>>()?,
            labels: query.label,
            names: query
                .name
                .into_iter()
                .map(Pattern::parse)
                .collect::<Result<_>>()?,
            ids: query
                .id
                .into_iter()
                .map(Pattern::parse)
                .collect::<Result<_>>()?,
            states: query.status,
            health: query.health,
            volumes: query.volume,
            ancestors: query.ancestor,
            networks: query.network,
            published: query
                .publish
                .iter()
                .map(|s| port_range(s))
                .collect::<Result<_>>()?,
            exposed: query
                .expose
                .iter()
                .map(|s| port_range(s))
                .collect::<Result<_>>()?,
        })
    }

    // Bolt images are flat. Resolve local aliases once, without initiating a
    // deferred pull. IDs also identify jobs whose original tag has moved.
    pub(super) fn ancestor_ids<'a>(
        &self,
        base: &Path,
        ids: impl Iterator<Item = &'a str> + Clone,
    ) -> Result<Option<BTreeSet<String>>> {
        if self.ancestors.is_empty() {
            return Ok(None);
        }
        let mut selected = BTreeSet::new();
        for value in &self.ancestors {
            // Even "sha256:dev" is a legal local tag. Prefer an exact
            // materialized name over interpreting a string as a digest.
            if let Ok(image) = crate::image::resolve(base, value) {
                selected.insert(format!("sha256:{}", image.id()));
                continue;
            }
            if crate::registry::claimed(base, value)? {
                // A pending or broken exact tag must not match an unrelated ID.
                continue;
            }
            let prefix = if let Some(id) = value.strip_prefix("sha256:") {
                ensure!(image_prefix(id), "invalid image ID");
                id
            } else if image_prefix(value) {
                value.as_str()
            } else {
                continue;
            };
            let prefix = format!("sha256:{}", prefix.to_ascii_lowercase());
            let mut matches = ids.clone().filter(|id| id.starts_with(&prefix));
            if let Some(first) = matches.next() {
                ensure!(matches.all(|id| id == first), "ambiguous image ID");
                selected.insert(first.to_owned());
            }
        }
        Ok(Some(selected))
    }

    pub(super) fn matches_network(&self, mode: &str) -> bool {
        self.networks.is_empty()
            || self
                .networks
                .iter()
                .any(|n| super::networks::matches_network(mode, n))
    }

    pub(super) fn matches_ports<'a>(
        &self,
        mut exposed: impl Iterator<Item = &'a (u16, Protocol)>,
        assigned: &[Assigned],
    ) -> bool {
        // Docker combines publish and expose as alternatives, with publish
        // matching live host ports and expose matching container ports.
        (self.published.is_empty() && self.exposed.is_empty())
            || exposed.any(|&(port, protocol)| listed(&self.exposed, port, protocol))
            || assigned
                .iter()
                .any(|a| listed(&self.published, a.host.port(), a.protocol))
    }

    pub(super) fn matches_exit(&self, code: Option<i32>) -> bool {
        self.exit_codes.is_empty()
            || code.is_some_and(|code| self.exit_codes.contains(&i64::from(code)))
    }

    pub(super) fn matches_health(&self, status: Option<&str>) -> bool {
        let status = status.unwrap_or("none");
        self.health.is_empty() || self.health.iter().any(|value| value == status)
    }

    pub(super) fn matches_labels(&self, labels: &super::labels::Labels) -> bool {
        self.labels.matches(labels.map())
    }

    pub(super) fn matches_mounts(&self, entries: &[crate::mounts::Mount]) -> bool {
        self.volumes.is_empty()
            || entries.iter().any(|entry| {
                self.volumes.iter().any(|v| {
                    entry.volume_name() == Some(v.as_str())
                        || entry.target().to_str() == Some(v.as_str())
                })
            })
    }

    pub(super) fn matches(&self, id: &str, name: &str, state: &str, all: bool) -> bool {
        // A status filter explicitly selects non-running records as well.
        let visible = if self.states.is_empty() {
            all || matches!(state, "running" | "paused" | "restarting")
        } else {
            self.states.iter().any(|s| s == state)
        };
        visible
            && (self.ids.is_empty() || self.ids.iter().any(|p| p.matches(id)))
            && (self.names.is_empty()
                || self
                    .names
                    .iter()
                    .any(|p| p.matches(name) || p.matches(name.strip_prefix('/').unwrap_or(name))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_sets_arrays_and_visibility() -> Result<()> {
        let f = Filters::parse(Some(
            "%7B%22name%22%3A%7B%22%5E%2Fdb%24%22%3Atrue%7D%2C%22status%22%3A%7B%22exited%22%3Atrue%7D%7D",
        ))?;
        assert!(f.matches("aaaa", "/db", "exited", false));
        assert!(!f.matches("aaaa", "/db", "running", true));
        assert!(!f.matches("aaaa", "/db2", "exited", true));
        let mixed = Filters::parse(Some(
            r#"{"name":["^web","db"],"id":["^ab","999$"],"status":["running","created"]}"#,
        ))?;
        assert!(mixed.matches("abc", "/web.1", "created", false));
        assert!(mixed.matches("c999", "/prod-db", "running", false));
        assert!(!mixed.matches("cab", "/web", "running", true));
        assert!(!mixed.matches("abc", "/worker", "running", true));
        let f = Filters::parse(Some(r#"{"name":["^app\\.1$"]}"#))?;
        assert!(f.matches("id", "/app.1", "running", false));
        assert!(!f.matches("id", "/appx1", "running", false));
        assert!(!f.matches("id", "/app.1", "exited", false));
        assert!(f.matches("id", "/app.1", "exited", true));
        assert!(Pattern::parse("app.1".into())?.matches("appx1"));
        Ok(())
    }

    #[test]
    fn creation_boundaries_are_literals_and_exit_codes_are_alternatives() -> Result<()> {
        let f = Filters::parse(Some(
            r#"{"before":{"/web.1":true},"since":["abc123"],"exited":{"0":true,"137":true}}"#,
        ))?;
        assert_eq!(f.before.as_deref(), Some("web.1"));
        assert_eq!(f.since.as_deref(), Some("abc123"));
        assert!(f.matches_exit(Some(137)));
        assert!(f.matches_exit(Some(0)));
        assert!(!f.matches_exit(Some(1)));
        assert!(!f.matches_exit(None));
        assert!(Filters::default().matches_exit(None));
        Ok(())
    }

    #[test]
    fn port_filters_use_distinct_sides_and_combine_as_alternatives() -> Result<()> {
        let f = Filters::parse(Some(
            r#"{"publish":{"3000-3002/tcp":true,"53/udp":true},"expose":["80","443"]}"#,
        ))?;
        let published = |host: u16, target, protocol| Assigned {
            host: ([127, 0, 0, 1], host).into(),
            target,
            protocol,
        };
        let (tcp, udp) = (Protocol::Tcp, Protocol::Udp);
        assert!(f.matches_ports([(8080, tcp)].iter(), &[published(3002, 8080, tcp)]));
        assert!(f.matches_ports([(443, tcp)].iter(), &[]));
        assert!(f.matches_ports([(5353, udp)].iter(), &[published(53, 5353, udp)]));
        assert!(!f.matches_ports([(443, udp)].iter(), &[published(3002, 443, udp)]));
        assert!(!f.matches_ports([(3001, tcp)].iter(), &[published(80, 3001, tcp)]));
        assert!(!f.matches_ports([(8080, tcp)].iter(), &[published(3003, 8080, tcp)]));
        assert!(!f.matches_ports([].iter(), &[]));
        assert!(Filters::default().matches_ports([].iter(), &[]));
        Ok(())
    }

    #[test]
    fn id_prefix_requires_a_single_distinct_image() -> Result<()> {
        let f = Filters::parse(Some(r#"{"ancestor":["sha256:123456789abc"]}"#))?;
        let a = format!("sha256:123456789abc{}", "f".repeat(52));
        let b = format!("sha256:123456789abc{}", "e".repeat(52));
        let base = Path::new(".");
        let ids = f
            .ancestor_ids(base, [a.as_str(), a.as_str()].into_iter())?
            .unwrap();
        assert_eq!(ids.len(), 1);
        assert!(ids.contains(&a));
        assert!(f
            .ancestor_ids(base, [a.as_str(), b.as_str()].into_iter())
            .is_err());
        Ok(())
    }

    #[test]
    fn reject_invalid_filters_without_widening_a_list() {
        for raw in [
            "%",
            "%0",
            "%zz",
            "%ff",
            "%257B%257D",
            "[]",
            "null",
            r#"{"name":[]}"#,
            r#"{"name":[""]}"#,
            r#"{"name":["^$"]}"#,
            r#"{"name":{"foo":false}}"#,
            r#"{"name":[".*"]}"#,
            r#"{"status":["started"]}"#,
            r#"{"exited":[1]}"#,
            r#"{"exited":["1","oops"]}"#,
            r#"{"exited":["9223372036854775808"]}"#,
            r#"{"since":[""]}"#,
            r#"{"since":["//first"]}"#,
            r#"{"before":["^web"]}"#,
            r#"{"before":["one","two"]}"#,
            r#"{"since":{"one":true,"one":true}}"#,
            r#"{"before":["one"],"before":["two"]}"#,
            r#"{"unsupported":["foo"]}"#,
            r#"{"network":[".*"]}"#,
            r#"{"ancestor":["demo@sha256:dead"]}"#,
            r#"{"ancestor":["../demo"]}"#,
            r#"{"expose":["80/sctp"]}"#,
            r#"{"expose":["65536"]}"#,
            r#"{"publish":["0"]}"#,
            r#"{"publish":["81-80"]}"#,
            r#"{"publish":["80-"]}"#,
            r#"{"publish":["80","80/tcp/tcp"]}"#,
            r#"{"name":["a"],"name":["b"]}"#,
            r#"{"id":"abc"}"#,
        ] {
            assert!(Filters::parse(Some(raw)).is_err(), "{raw}");
        }
        let many = serde_json::json!({"name":vec!["job";65]}).to_string();
        assert!(Filters::parse(Some(&many)).is_err());
        assert!(Pattern::parse("x".repeat(130)).is_err());
        assert_eq!(decode_query_value("a%2Bb+c%252e").unwrap(), "a+b c%2e");
    }
}

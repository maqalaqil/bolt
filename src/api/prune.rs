//! Reclaim completed API records without signalling processes or deleting data.
use super::{
    filters::{decode_query_value, values},
    labels, query_args, Http, Reply, State,
};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::json;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Filters {
    label: labels::Filter,
    #[serde(rename = "label!")]
    exclude: labels::Filter,
    #[serde(deserialize_with = "values")]
    until: Vec<String>,
    #[serde(deserialize_with = "values")]
    dangling: Vec<String>,
}

impl Filters {
    pub(super) fn parse(query: &str) -> Result<Self> {
        let mut args = query_args(query)?;
        let filters = args.remove("filters");
        ensure!(args.is_empty(), "unsupported prune query");
        let Some(encoded) = filters else {
            return Ok(Self::default());
        };
        let raw = decode_query_value(encoded)?;
        // A serde struct also accepts positional arrays. In particular, []
        // must never select every record on a destructive route.
        ensure!(raw.trim_start().starts_with('{'), "expected filters object");
        Ok(serde_json::from_str(&raw)?)
    }

    pub(super) fn for_networks(query: &str) -> Result<Self> {
        let filters = Self::parse(query)?;
        ensure!(
            filters.until.is_empty() && filters.dangling.is_empty(),
            "network prune only accepts label filters"
        );
        Ok(filters)
    }

    /// Whether the labels match, and no excluded one does.
    pub(super) fn accepts(&self, labels: &labels::Map) -> bool {
        self.label.matches(labels) && (self.exclude.is_empty() || !self.exclude.matches(labels))
    }

    /// Whether named images stay, which is the default.
    pub(super) fn dangling(&self) -> Result<bool> {
        match self.dangling.as_slice() {
            [] => Ok(true),
            [value] => super::boolean(Some(value)),
            _ => anyhow::bail!("expected one dangling filter"),
        }
    }

    pub(super) fn cutoff(&self, now: SystemTime) -> Result<Option<SystemTime>> {
        let value = match self.until.as_slice() {
            [] => return Ok(None),
            [value] => value.as_str(),
            _ => anyhow::bail!("expected one until filter"),
        };
        let (digits, scale) = match value.as_bytes().last() {
            Some(b's') => (&value[..value.len() - 1], 1),
            Some(b'm') => (&value[..value.len() - 1], 60),
            Some(b'h') => (&value[..value.len() - 1], 3600),
            _ => (value, 0),
        };
        ensure!(
            !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()),
            "expected Unix seconds or an integer duration in s, m or h"
        );
        let count = digits.parse::<u64>()?;
        let at = if scale == 0 {
            // Keep the same range as event timestamps. A millisecond value
            // accidentally supplied as seconds would otherwise select all jobs.
            let timestamp = Duration::from_secs(count);
            ensure!(
                timestamp.as_nanos() <= i64::MAX as u128,
                "timestamp out of range"
            );
            UNIX_EPOCH.checked_add(timestamp)
        } else {
            now.checked_sub(Duration::from_secs(
                count.checked_mul(scale).context("until filter overflow")?,
            ))
        };
        Ok(Some(at.context("until filter out of range")?))
    }
}

impl State {
    pub(super) fn prune(&mut self, query: &str) -> Result<Reply> {
        // Validate the complete request before dropping any leases or records.
        let filters = Filters::parse(query)?;
        ensure!(
            filters.dangling.is_empty(),
            "dangling is a filter for images"
        );
        let now = SystemTime::now();
        let cutoff = filters.cutoff(now)?;
        let mut deleted = Vec::new();
        for (id, c) in &self.jobs {
            // A created record can already have a queued start or attach.
            // Only a reaped child has a final status and can be reclaimed.
            let Some(code) = c.exit.get().filter(|_| !c.restarting()) else {
                continue;
            };
            let labels = c.options.labels.map();
            if cutoff.is_some_and(|at| c.created > at) || !filters.accepts(labels) {
                continue;
            }
            if let Some(removed) = &c.removed {
                removed.set(Some(code));
            }
            c.events.record("destroy", now);
            deleted.push(id.clone());
        }
        for id in &deleted {
            if let Some(container) = self.jobs.remove(id) {
                self.discard(id, container);
            }
        }
        if !deleted.is_empty() {
            self.execs.retain(|_, r| self.jobs.contains_key(&r.owner));
            self.auto_remove
                .retain(|(id, _)| self.jobs.contains_key(id));
        }
        // Counting the bytes would mean reading every deleted directory.
        Ok(Http(
            200,
            json!({"ContainersDeleted":deleted,"SpaceReclaimed":0}),
        ))
    }
}

//! What an image declares besides its command: volumes, ports, a stop signal,
//! labels and a health check. Most images have few of these, so they are kept
//! apart from the settings that every start needs.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// Build tools store whole dependency lists in labels.
pub const MAX_BYTES: usize = 1024 * 1024;

const CHECK_FIELDS: [&str; 6] = [
    "Test",
    "Interval",
    "Timeout",
    "StartPeriod",
    "StartInterval",
    "Retries",
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default, deny_unknown_fields)]
pub struct Metadata {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    volumes: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    exposed_ports: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    stop_signal: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    labels: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    healthcheck: Option<Value>,
}

impl Metadata {
    /// Read the `config` object of an image. Values are checked when a
    /// container uses them, because an image can be useful without them.
    pub(super) fn from_oci(config: &Value) -> Result<Option<Box<Self>>> {
        let object = |key: &str| -> Result<Map<String, Value>> {
            match &config[key] {
                Value::Null => Ok(Map::new()),
                Value::Object(map) => Ok(map.clone()),
                _ => anyhow::bail!("invalid image {key}"),
            }
        };
        let names = |key: &str| object(key).map(|map| map.into_iter().map(|(name, _)| name));
        let text = |value: &Value, key: &str| {
            let text = value.as_str().map(str::to_owned);
            text.with_context(|| format!("non-string in image {key}"))
        };
        let mut healthcheck = object("Healthcheck")?;
        healthcheck.retain(|key, _| CHECK_FIELDS.contains(&key.as_str()));
        let metadata = Self {
            volumes: names("Volumes")?.collect(),
            exposed_ports: names("ExposedPorts")?.collect(),
            stop_signal: match &config["StopSignal"] {
                Value::Null => String::new(),
                value => text(value, "StopSignal")?,
            },
            labels: object("Labels")?
                .into_iter()
                .map(|(key, value)| Ok((key, text(&value, "Labels")?)))
                .collect::<Result<_>>()?,
            healthcheck: (!healthcheck.is_empty()).then_some(Value::Object(healthcheck)),
        };
        Ok((metadata != Self::default()).then(|| Box::new(metadata)))
    }

    pub(super) fn validate(&self) -> Result<usize> {
        let size = serde_json::to_vec(self)?.len();
        ensure!(size <= MAX_BYTES, "image labels and metadata exceed 1 MiB");
        Ok(size)
    }

    pub(crate) fn volumes(&self) -> impl Iterator<Item = &str> {
        self.volumes.iter().map(String::as_str)
    }

    pub(crate) fn exposed_ports(&self) -> &[String] {
        &self.exposed_ports
    }

    pub(crate) fn stop_signal(&self) -> Option<&str> {
        Some(self.stop_signal.as_str()).filter(|signal| !signal.is_empty())
    }

    pub(crate) fn labels(&self) -> &BTreeMap<String, String> {
        &self.labels
    }

    pub(crate) fn healthcheck(&self) -> Option<&Value> {
        self.healthcheck.as_ref()
    }

    /// Add the fields in the form that `docker image inspect` shows.
    pub(super) fn describe(&self, config: &mut Value) {
        let set = |names: &[String]| {
            let entries = names.iter().map(|name| (name.clone(), json!({})));
            Value::Object(entries.collect())
        };
        if !self.volumes.is_empty() {
            config["Volumes"] = set(&self.volumes);
        }
        if !self.exposed_ports.is_empty() {
            config["ExposedPorts"] = set(&self.exposed_ports);
        }
        if !self.stop_signal.is_empty() {
            config["StopSignal"] = json!(self.stop_signal);
        }
        if !self.labels.is_empty() {
            config["Labels"] = json!(self.labels);
        }
        if let Some(check) = &self.healthcheck {
            config["Healthcheck"] = check.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_fields_survive_storage_and_look_like_docker() -> Result<()> {
        let config = json!({
            "Volumes":{"/data":{},"/logs":null}, "ExposedPorts":{"80/tcp":{},"53/udp":{}},
            "StopSignal":"SIGQUIT", "Labels":{"a":"b","long":"x".repeat(200_000)},
            "Healthcheck":{"Test":["CMD","true"],"Interval":1000,"Future":1}, "Shell":["sh"]
        });
        let metadata = Metadata::from_oci(&config)?.unwrap();
        metadata.validate()?;
        let stored: Metadata = serde_json::from_slice(&serde_json::to_vec(&metadata)?)?;
        assert_eq!(stored, *metadata);
        let mut shown = json!({});
        stored.describe(&mut shown);
        let mut expected = config;
        expected["Volumes"]["/logs"] = json!({});
        expected.as_object_mut().unwrap().remove("Shell");
        expected["Healthcheck"]
            .as_object_mut()
            .unwrap()
            .remove("Future");
        assert_eq!(shown, expected);
        Ok(())
    }

    #[test]
    fn empty_fields_need_no_record_and_malformed_ones_are_refused() -> Result<()> {
        for empty in [
            json!({}),
            json!({"Volumes":null,"ExposedPorts":{},"StopSignal":"","Labels":null,"Healthcheck":{}}),
        ] {
            assert!(Metadata::from_oci(&empty)?.is_none());
        }
        for bad in [
            json!({"Volumes":["/data"]}),
            json!({"ExposedPorts":"80"}),
            json!({"StopSignal":3}),
            json!({"Labels":{"a":1}}),
            json!({"Healthcheck":"true"}),
        ] {
            assert!(Metadata::from_oci(&bad).is_err(), "{bad}");
        }
        let large = json!({"Labels":{"a":"x".repeat(MAX_BYTES)}});
        assert!(Metadata::from_oci(&large)?.unwrap().validate().is_err());
        Ok(())
    }
}

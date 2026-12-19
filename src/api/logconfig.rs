//! Docker's logging options. Bolt stores all output in its own format, and
//! the drivers "json-file" and "local" select only how much of it to keep.
use crate::logfile::Limits;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::{collections::BTreeMap, ffi::OsString};

type Labels = BTreeMap<String, String>;

#[derive(Debug, Default)]
pub(super) struct Config {
    driver: String,
    options: Map<String, Value>,
    pub(super) limits: Limits,
}

impl Config {
    /// Take the options out of a create request, which has only known
    /// options left afterwards.
    pub(super) fn take(body: &mut Value) -> Result<Self> {
        let Some(host) = body.get_mut("HostConfig").and_then(Value::as_object_mut) else {
            return Ok(Self::default());
        };
        let given = match host.remove("LogConfig") {
            None | Some(Value::Null) => return Ok(Self::default()),
            Some(given) => given,
        };
        let fields = given.as_object().context("LogConfig must be an object")?;
        if let Some(name) = fields.keys().find(|k| *k != "Type" && *k != "Config") {
            bail!("unsupported LogConfig option {name:?}");
        }
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let driver = match fields.get("Type") {
            None | Some(Value::Null) => String::new(),
            Some(name) => text(name).context("log driver must be a string")?,
        };
        let options = match fields.get("Config") {
            None | Some(Value::Null) => Map::new(),
            Some(map) => map
                .as_object()
                .context("log options must be an object")?
                .clone(),
        };
        Self::parse(driver, options)
    }

    fn parse(driver: String, options: Map<String, Value>) -> Result<Self> {
        ensure!(
            matches!(driver.as_str(), "" | "json-file" | "local" | "none"),
            "unsupported log driver {driver:?}. Bolt supports json-file, local and none"
        );
        let mut limits = Limits::default();
        for (name, value) in &options {
            let value = value.as_str().context("log options must be strings")?;
            ensure!(driver != "none", "invalid logging opts for driver none");
            match name.as_str() {
                "max-size" => limits.size = size(value)?,
                "max-file" => {
                    limits.files = value.parse().ok().filter(|n| *n > 0).with_context(|| {
                        format!("invalid max-file {value:?}, expected a positive number")
                    })?;
                }
                // Only shown by `docker logs --details`.
                "labels" | "env" => {}
                // Rotated files are small, and output never waits for them.
                "compress" if matches!(value, "true" | "false") => {}
                "mode" if matches!(value, "blocking" | "non-blocking") => {}
                _ => bail!("unsupported log option {name:?} with value {value:?}"),
            }
        }
        Ok(Self {
            driver,
            options,
            limits,
        })
    }

    pub(super) fn stores(&self) -> bool {
        self.driver != "none"
    }

    pub(super) fn inspect(&self) -> Value {
        let driver = if self.driver.is_empty() {
            "local"
        } else {
            &self.driver
        };
        json!({"Type":driver,"Config":self.options})
    }

    /// The labels and variables that the user selected for each line.
    pub(super) fn details(&self, labels: &Labels, env: &[(OsString, OsString)]) -> String {
        let names = |option: &str| {
            let list = self.options.get(option).and_then(Value::as_str);
            list.unwrap_or_default().split(',').map(str::trim)
        };
        let mut found = BTreeMap::new();
        for name in names("labels") {
            if let Some(value) = labels.get(name) {
                found.insert(name, value.clone());
            }
        }
        for name in names("env") {
            if let Some((_, value)) = env.iter().find(|(key, _)| key == name) {
                found.insert(name, value.to_string_lossy().into_owned());
            }
        }
        let pairs: Vec<_> = found.iter().map(|(k, v)| format!("{k}={v}")).collect();
        pairs.join(",")
    }
}

fn size(text: &str) -> Result<u64> {
    let lower = text.trim().to_ascii_lowercase();
    let number = lower.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let shift = match &lower[number.len()..] {
        "" | "b" => 0,
        "k" | "kb" | "kib" => 10,
        "m" | "mb" | "mib" => 20,
        "g" | "gb" | "gib" => 30,
        _ => bail!("invalid log size {text:?}"),
    };
    // Docker's own name for no limit.
    if lower == "-1" {
        return Ok(u64::MAX);
    }
    let number: u64 = number
        .parse()
        .with_context(|| format!("invalid log size {text:?}"))?;
    let size = number
        .checked_mul(1 << shift)
        .context("log size too large")?;
    ensure!(size > 0, "log size must be positive");
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(driver: &str, options: Value) -> Result<Config> {
        Config::parse(driver.into(), options.as_object().unwrap().clone())
    }

    #[test]
    fn options_select_limits_and_details() {
        let config = parse(
            "json-file",
            json!({"max-size":"10k","max-file":"3","labels":"team,none","env":"COLOR"}),
        )
        .unwrap();
        let limits = Limits {
            size: 10 << 10,
            files: 3,
        };
        assert_eq!(config.limits, limits);
        assert_eq!(config.inspect()["Config"]["max-size"], "10k");
        let labels = [("team", "web"), ("x", "y")].map(|(k, v)| (k.to_owned(), v.to_owned()));
        let env = [("COLOR", "blue"), ("B", "c")].map(|(k, v)| (k.into(), v.into()));
        assert_eq!(config.details(&labels.into(), &env), "COLOR=blue,team=web");
        assert_eq!(Config::default().details(&Labels::new(), &env), "");
        assert_eq!(Config::default().limits, Limits::default());
        assert!(!parse("none", json!({})).unwrap().stores());
    }

    #[test]
    fn unknown_drivers_and_options_are_errors() {
        for (driver, options) in [
            ("syslog", json!({})),
            ("none", json!({"max-size":"1m"})),
            ("", json!({"bad":"1"})),
            ("", json!({"tag":"x"})),
            ("", json!({"max-size":"x"})),
            ("", json!({"max-size":"0"})),
            ("", json!({"max-size":"99999999999g"})),
            ("", json!({"max-file":"0"})),
            ("", json!({"max-file":2})),
            ("", json!({"mode":"fast"})),
        ] {
            assert!(
                parse(driver, options.clone()).is_err(),
                "{driver} {options}"
            );
        }
    }
}

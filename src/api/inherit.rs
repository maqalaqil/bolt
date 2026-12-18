//! Complete a new container's options with what its image declares. The
//! request always wins.
use super::{health, signals, CreateOptions};
use crate::{
    config::Metadata,
    mounts::{self, Mount},
};
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Map, Value};

impl CreateOptions {
    pub(super) fn inherit(&mut self, image: &Metadata, entries: &mut Vec<Mount>) -> Result<()> {
        if image.volumes().next().is_some() {
            mounts::declare(entries, image.volumes())
                .map_err(|e| anyhow!("the image declares a volume that cannot be used: {e:#}"))?;
            let shown = &mut self.mounts.get_or_insert_default().volumes;
            for target in image.volumes() {
                shown.entry(target).or_insert_with(|| json!({}));
            }
        }
        if self.stop.signal.is_none() {
            if let Some(name) = image.stop_signal() {
                signals::signal(name)
                    .with_context(|| format!("the image declares the stop signal {name:?}"))?;
                self.stop.signal = Some(name.into());
            }
        }
        self.labels.inherit(image.labels());
        if let Some(value) = image.healthcheck() {
            let declared = health::Config::parse(value)
                .map_err(|e| anyhow!("the image declares an unusable health check: {e:#}"))?;
            let own = self.health.take().map(|own| *own).unwrap_or_default();
            self.health = declared.map(|declared| Box::new(own.or(declared)));
        }
        self.exposed = image.exposed_ports().into();
        Ok(())
    }

    /// Ports of the image and of the request. Neither opens anything.
    pub(super) fn exposed_ports(&self) -> Option<Value> {
        let own = self.ports.as_ref().map(|ports| ports.exposed());
        if self.exposed.is_empty() {
            return own;
        }
        let declared = self.exposed.iter().map(|port| (port.clone(), json!({})));
        let mut ports: Map<String, Value> = declared.collect();
        if let Some(Value::Object(own)) = own {
            ports.extend(own);
        }
        Some(Value::Object(ports))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Defaults;

    fn inherited(request: Value, image: Value) -> Result<(CreateOptions, Vec<Mount>)> {
        let mut body = json!({"Image":"demo","Cmd":["true"],"HostConfig":{"NetworkMode":"none"}});
        for (key, value) in request.as_object().unwrap() {
            if key == "HostConfig" {
                body[key]["Binds"] = value["Binds"].clone();
            } else {
                body[key] = value.clone();
            }
        }
        let (_, mut job, mut options) = super::super::parse_create(body.to_string().as_bytes())?;
        let image = Defaults::from_oci(&image)?;
        options.inherit(image.metadata().unwrap(), &mut job.mounts)?;
        Ok((options, job.mounts))
    }

    fn image() -> Value {
        json!({
            "Volumes":{"/data":{},"/logs/":{}}, "ExposedPorts":{"80/tcp":{},"53/udp":{}},
            "StopSignal":"SIGRTMIN+3", "Labels":{"a":"image","b":"image"},
            "Healthcheck":{"Test":["CMD","check"],"Interval":2_000_000,"Retries":7}
        })
    }

    #[test]
    fn a_plain_request_gets_everything_the_image_declares() -> Result<()> {
        let (options, entries) = inherited(json!({}), image())?;
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(Mount::anonymous));
        let shown = &options.mounts.as_ref().unwrap().volumes;
        assert_eq!(json!(shown), image()["Volumes"]);
        assert_eq!(options.stop.signal.as_deref(), Some("SIGRTMIN+3"));
        assert_eq!(json!(options.labels.map()), image()["Labels"]);
        assert_eq!(json!(options.health), image()["Healthcheck"]);
        assert_eq!(options.exposed_ports().unwrap(), image()["ExposedPorts"]);
        Ok(())
    }

    #[test]
    fn the_request_wins_field_by_field() -> Result<()> {
        let request = json!({
            "HostConfig":{"Binds":["own:/logs"]}, "StopSignal":"INT", "Labels":{"a":"own"},
            "Healthcheck":{"Interval":3_000_000}, "ExposedPorts":{"81/tcp":{}}
        });
        let (options, entries) = inherited(request, image())?;
        assert_eq!(entries.len(), 2);
        let logs = entries.iter().find(|m| m.target().ends_with("logs"));
        assert_eq!(logs.unwrap().volume_name(), Some("own"));
        assert_eq!(options.stop.signal.as_deref(), Some("INT"));
        assert_eq!(json!(options.labels.map()), json!({"a":"own","b":"image"}));
        assert_eq!(
            json!(options.health),
            json!({"Test":["CMD","check"],"Interval":3_000_000,"Retries":7})
        );
        assert_eq!(
            options.exposed_ports().unwrap().as_object().unwrap().len(),
            3
        );
        let off = json!({"Healthcheck":{"Test":["NONE"]}});
        let (options, _) = inherited(off, image())?;
        assert!(health::Health::new(options.health.as_deref())?.is_none());
        Ok(())
    }

    #[test]
    fn unusable_declarations_are_reported() {
        for (image, expected) in [
            (json!({"StopSignal":"SIGNOPE"}), "SIGNOPE"),
            (json!({"Volumes":{"/proc":{}}}), "/proc"),
            (json!({"Healthcheck":{"Test":["ODD"]}}), "health check"),
        ] {
            let error = inherited(json!({}), image).unwrap_err();
            assert!(format!("{error:#}").contains(expected), "{error:#}");
        }
    }
}

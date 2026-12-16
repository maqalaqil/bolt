//! What the engine already has for one project. Labels tie every object to
//! its project, the same way Docker Compose does it.
use super::engine::{encode, label_filter, status, Engine};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value as Json};
use std::{collections::BTreeMap, path::Path};

pub(super) const PROJECT: &str = "com.docker.compose.project";
pub(super) const SERVICE: &str = "com.docker.compose.service";
pub(super) const NUMBER: &str = "com.docker.compose.container-number";
pub(super) const ONEOFF: &str = "com.docker.compose.oneoff";
pub(super) const HASH: &str = "com.docker.compose.config-hash";
/// Settings of a volume or network. Docker Compose calculates its own hash
/// differently, and it offers to delete a volume whose `HASH` does not match.
/// It accepts objects without one, so Bolt keeps its value elsewhere.
pub(super) const SETTINGS: &str = "bolt.compose.settings-hash";
pub(super) const IMAGE: &str = "com.docker.compose.image";
pub(super) const NETWORK: &str = "com.docker.compose.network";
pub(super) const VOLUME: &str = "com.docker.compose.volume";

#[derive(Clone, Debug)]
pub(super) struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    /// One word, such as `running` or `exited`.
    pub state: String,
    /// The sentence that `docker ps` shows.
    pub status: String,
    pub labels: BTreeMap<String, String>,
    pub raw: Json,
}

impl Container {
    fn new(raw: &Json) -> Option<Self> {
        let text = |key: &str| Some(raw.get(key)?.as_str()?.to_owned());
        let labels = raw.get("Labels").and_then(Json::as_object);
        Some(Self {
            id: text("Id")?,
            name: raw["Names"][0]
                .as_str()
                .unwrap_or_default()
                .trim_start_matches('/')
                .to_owned(),
            image: text("Image").unwrap_or_default(),
            state: text("State").unwrap_or_default(),
            status: text("Status").unwrap_or_default(),
            labels: labels
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect(),
            raw: raw.clone(),
        })
    }

    pub fn label(&self, key: &str) -> &str {
        self.labels.get(key).map(String::as_str).unwrap_or_default()
    }

    pub fn service(&self) -> &str {
        self.label(SERVICE)
    }

    pub fn number(&self) -> u32 {
        self.label(NUMBER).parse().unwrap_or(0)
    }

    pub fn oneoff(&self) -> bool {
        self.label(ONEOFF).eq_ignore_ascii_case("true")
    }

    pub fn running(&self) -> bool {
        matches!(&self.state[..], "running" | "paused" | "restarting")
    }
}

/// All containers of a project, by service and then by number.
pub(super) fn containers(engine: &mut Engine, project: &str) -> Result<Vec<Container>> {
    let filter = label_filter(&[format!("{PROJECT}={project}")]);
    let found = engine.call(
        "GET",
        &format!("/containers/json?all=1&filters={filter}"),
        None,
    )?;
    let found = found
        .as_array()
        .context("invalid container list from the engine")?;
    let mut found: Vec<Container> = found.iter().filter_map(Container::new).collect();
    found.sort_by(|a, b| {
        (a.service(), a.number(), &a.name).cmp(&(b.service(), b.number(), &b.name))
    });
    Ok(found)
}

/// Two directories can give the same project name. Docker would silently
/// replace or stop the other project's containers.
pub(super) fn same_directory(found: &[Container], project: &str, dir: &Path) -> Result<()> {
    let label = format!("{PROJECT}.working_dir");
    let other = found
        .iter()
        .map(|container| container.label(&label))
        .find(|owner| !owner.is_empty() && Path::new(owner) != dir);
    if let Some(owner) = other {
        bail!(
            "project {project:?} was started from {owner}. Use -p {project} to control that project, or give this one another name"
        );
    }
    Ok(())
}

/// The networks or volumes that carry this project's label, with their
/// configuration hash.
pub(super) fn owned(
    engine: &mut Engine,
    kind: &str,
    project: &str,
) -> Result<BTreeMap<String, String>> {
    let filter = label_filter(&[format!("{PROJECT}={project}")]);
    let found = engine.call("GET", &format!("/{kind}?filters={filter}"), None)?;
    let list = if kind == "volumes" {
        &found["Volumes"]
    } else {
        &found
    };
    Ok(list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let hash = item["Labels"][SETTINGS].as_str().unwrap_or_default();
            Some((item.get("Name")?.as_str()?.to_owned(), hash.to_owned()))
        })
        .collect())
}

pub(super) fn exists(engine: &mut Engine, kind: &str, name: &str) -> Result<bool> {
    match engine.call("GET", &format!("/{kind}/{}", encode(name)), None) {
        Ok(_) => Ok(true),
        Err(e) if status(&e) == Some(404) => Ok(false),
        Err(e) => Err(e),
    }
}

pub(super) fn inspect(engine: &mut Engine, id: &str) -> Result<Json> {
    engine.call("GET", &format!("/containers/{}/json", encode(id)), None)
}

pub(super) fn stop(engine: &mut Engine, id: &str, seconds: Option<u32>) -> Result<()> {
    let query = seconds.map(|s| format!("?t={s}")).unwrap_or_default();
    let path = format!("/containers/{}/stop{query}", encode(id));
    ignore_missing(engine.call("POST", &path, None))
}

pub(super) fn remove(engine: &mut Engine, id: &str, volumes: bool) -> Result<()> {
    let volumes = if volumes { "&v=1" } else { "" };
    let path = format!("/containers/{}?force=1{volumes}", encode(id));
    ignore_missing(engine.call("DELETE", &path, None))
}

pub(super) fn rename(engine: &mut Engine, id: &str, name: &str) -> Result<()> {
    let path = format!("/containers/{}/rename?name={}", encode(id), encode(name));
    engine.call("POST", &path, None).map(|_| ())
}

/// Someone else may have removed the object first.
fn ignore_missing(result: Result<Json>) -> Result<()> {
    match result {
        Err(e) if status(&e) != Some(404) => Err(e),
        _ => Ok(()),
    }
}

/// Create a declared network or volume.
pub(super) fn create(engine: &mut Engine, kind: &str, body: &Json) -> Result<()> {
    match engine.call("POST", &format!("/{kind}/create"), Some(body)) {
        Err(e) if status(&e) != Some(409) => Err(e),
        _ => Ok(()),
    }
}

/// The request body for a network or volume declaration.
pub(super) fn resource(kind: &str, project: &str, key: &str, entry: &yaml_serde::Mapping) -> Json {
    let text = |name: &str| entry.get(name).and_then(yaml_serde::Value::as_str);
    let map = |name: &str| -> BTreeMap<String, String> {
        let entries = entry.get(name).and_then(yaml_serde::Value::as_mapping);
        entries
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.as_str()?.to_owned(), super::schema::scalar(v)?)))
            .collect()
    };
    let flag = |name: &str| entry.get(name).and_then(yaml_serde::Value::as_bool);
    let mut labels = map("labels");
    labels.insert(PROJECT.into(), project.into());
    let label = if kind == "volumes" { VOLUME } else { NETWORK };
    labels.insert(label.into(), key.into());
    let mut body = json!({"Name": text("name").unwrap_or(key), "Labels": labels});
    if let Some(driver) = text("driver") {
        body["Driver"] = driver.into();
    }
    let options = map("driver_opts");
    if kind == "volumes" {
        if !options.is_empty() {
            body["DriverOpts"] = json!(options);
        }
        return body;
    }
    if !options.is_empty() {
        body["Options"] = json!(options);
    }
    for (name, field) in [
        ("internal", "Internal"),
        ("attachable", "Attachable"),
        ("enable_ipv4", "EnableIPv4"),
        ("enable_ipv6", "EnableIPv6"),
    ] {
        if let Some(value) = flag(name) {
            body[field] = value.into();
        }
    }
    if let Some(ipam) = entry.get("ipam").and_then(yaml_serde::Value::as_mapping) {
        let pools = ipam.get("config").and_then(yaml_serde::Value::as_sequence);
        let pools: Vec<Json> = pools
            .into_iter()
            .flatten()
            .map(|pool| {
                let mut out = json!({});
                for (name, field) in [
                    ("subnet", "Subnet"),
                    ("ip_range", "IPRange"),
                    ("gateway", "Gateway"),
                    ("aux_addresses", "AuxiliaryAddresses"),
                ] {
                    if let Some(value) = pool.get(name) {
                        out[field] = json!(value);
                    }
                }
                out
            })
            .collect();
        body["IPAM"] = json!({"Config": pools});
        if let Some(driver) = ipam.get("driver") {
            body["IPAM"]["Driver"] = json!(driver);
        }
        if let Some(options) = ipam.get("options") {
            body["IPAM"]["Options"] = json!(options);
        }
    }
    body
}

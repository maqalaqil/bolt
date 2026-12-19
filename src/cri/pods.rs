//! Pod sandboxes. A sandbox is one Bolt container that holds the pod's
//! network; the pod's containers join it, as Kubernetes expects.
use super::{
    engine::{self, Engine, ANNOTATIONS, IP, KIND, LABELS, SANDBOX},
    fields::Fields,
    images,
    proto::Auth,
};
use crate::api::grpc::wire::Message;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path};

/// The image whose only job is to keep a pod's namespaces alive.
pub(super) const PAUSE: &str = "registry.k8s.io/pause:3.10";
const NODE: u64 = 2;

pub(super) struct Metadata {
    pub name: String,
    pub uid: String,
    pub namespace: String,
    pub attempt: u64,
}

impl Metadata {
    fn read(fields: &Fields) -> Self {
        Self {
            name: fields.text(1),
            uid: fields.text(2),
            namespace: fields.text(3),
            attempt: fields.number(4),
        }
    }

    fn json(&self) -> Value {
        json!({"name": self.name, "uid": self.uid, "namespace": self.namespace,
               "attempt": self.attempt})
    }

    fn from_details(details: &Value) -> Self {
        let value: Value =
            serde_json::from_str(engine::label(details, engine::METADATA)).unwrap_or_default();
        let text = |key: &str| value[key].as_str().unwrap_or_default().to_owned();
        Self {
            name: text("name"),
            uid: text("uid"),
            namespace: text("namespace"),
            attempt: value["attempt"].as_u64().unwrap_or_default(),
        }
    }

    fn message(&self) -> Message {
        Message::default()
            .bytes(1, self.name.as_bytes())
            .bytes(2, self.uid.as_bytes())
            .bytes(3, self.namespace.as_bytes())
            .number(4, self.attempt)
    }
}

/// The Docker create body of a sandbox from a PodSandboxConfig.
fn sandbox_body(config: &Fields, metadata: &Metadata) -> Result<Value> {
    let linux = config.message(8)?;
    let namespaces = linux.message(2)?.message(1)?;
    let host_network = namespaces.number(1) == NODE;
    let dns = config.message(4)?;
    let mut ports = serde_json::Map::new();
    let mut exposed = serde_json::Map::new();
    for mapping in config.messages(5)? {
        let protocol = match mapping.number(1) {
            1 => "udp",
            _ => "tcp",
        };
        let (inside, outside) = (mapping.number(2), mapping.number(3));
        if inside == 0 || outside == 0 || host_network {
            continue;
        }
        let key = format!("{inside}/{protocol}");
        exposed.insert(key.clone(), json!({}));
        let host_ip = mapping.text(4);
        ports
            .entry(key)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .context("port list")?
            .push(json!({"HostIp": host_ip, "HostPort": outside.to_string()}));
    }
    let mut labels = engine::labels(
        "sandbox",
        &metadata.json(),
        &config.map(6)?,
        &config.map(7)?,
    );
    labels.insert(engine::LOG.into(), config.text(3).into());
    let mut host = json!({
        "NetworkMode": if host_network { "host" } else { "bridge" },
        "RestartPolicy": {"Name": "no"},
    });
    if !host_network {
        host["PortBindings"] = Value::Object(ports);
        host["Dns"] = json!(dns.texts(1));
        host["DnsSearch"] = json!(dns.texts(2));
        host["DnsOptions"] = json!(dns.texts(3));
    }
    let mut body = json!({
        "Image": PAUSE,
        "Labels": labels,
        "ExposedPorts": exposed,
        "HostConfig": host,
    });
    let hostname = config.text(2);
    if !hostname.is_empty() && !host_network {
        body["Hostname"] = hostname.into();
    }
    Ok(body)
}

/// RunPodSandbox: create and start the sandbox, pulling the pause image once.
pub(super) fn run(base: &Path, engine: &Engine, input: &[u8]) -> Result<Message> {
    let request = Fields::parse(input)?;
    let config = request.message(1)?;
    let metadata = Metadata::read(&config.message(1)?);
    if images::find(base, PAUSE, &images::Sizes::default())?.is_none() {
        images::pull(base, PAUSE, &Auth::default()).context("pulling the pause image")?;
    }
    let name = engine::safe_name(&[
        "k8s",
        "POD",
        &metadata.name,
        &metadata.namespace,
        &metadata.uid,
        &metadata.attempt.to_string(),
    ]);
    let id = engine.create(&name, &sandbox_body(&config, &metadata)?)?;
    if let Err(e) = engine.start(&id) {
        let _ = engine.remove(&id);
        return Err(e.context("starting the pod sandbox"));
    }
    Ok(Message::default().bytes(1, id.as_bytes()))
}

fn sandbox_id(input: &[u8]) -> Result<String> {
    Ok(Fields::parse(input)?.text(1))
}

/// The containers of one pod.
pub(super) fn members(engine: &Engine, sandbox: &str) -> Result<Vec<Value>> {
    Ok(engine
        .all("container")?
        .into_iter()
        .filter(|c| engine::label(c, SANDBOX) == sandbox)
        .collect())
}

/// StopPodSandbox: every container of the pod, then the sandbox. Stopping
/// something that is stopped or gone already succeeds, as the CRI asks.
pub(super) fn stop(engine: &Engine, input: &[u8]) -> Result<Message> {
    let id = sandbox_id(input)?;
    for member in members(engine, &id)? {
        if let Some(member) = member["Id"].as_str() {
            engine.stop(member, 10)?;
        }
    }
    if engine.inspect(&id)?.is_some() {
        engine.stop(&id, 0)?;
    }
    Ok(Message::default())
}

/// RemovePodSandbox: the pod's containers, then the sandbox; idempotent.
pub(super) fn remove(engine: &Engine, input: &[u8]) -> Result<Message> {
    let id = sandbox_id(input)?;
    for member in members(engine, &id)? {
        if let Some(member) = member["Id"].as_str() {
            engine.remove(member)?;
        }
    }
    engine.remove(&id)?;
    Ok(Message::default())
}

fn ready(details: &Value) -> bool {
    details["State"]["Running"].as_bool().unwrap_or(false)
}

fn address(details: &Value) -> String {
    let networks = &details["NetworkSettings"]["Networks"];
    networks
        .as_object()
        .into_iter()
        .flat_map(|all| all.values())
        .filter_map(|n| n["IPAddress"].as_str())
        .find(|ip| !ip.is_empty())
        .or_else(|| details["NetworkSettings"]["IPAddress"].as_str())
        .unwrap_or_else(|| engine::label(details, IP))
        .to_owned()
}

fn map_message(mut message: Message, field: u64, map: &BTreeMap<String, String>) -> Message {
    for (key, value) in map {
        message = message.entry(field, key, value.as_bytes());
    }
    message
}

/// PodSandboxStatus. An unknown sandbox is an error, as for containerd.
pub(super) fn status(engine: &Engine, input: &[u8]) -> Result<Message> {
    let id = sandbox_id(input)?;
    let details = engine
        .inspect(&id)?
        .filter(|d| engine::label(d, KIND) == "sandbox")
        .with_context(|| format!("pod sandbox {id} not found"))?;
    let network = Message::default().bytes(1, address(&details).as_bytes());
    let mut status = Message::default()
        .bytes(1, id.as_bytes())
        .message(2, &Metadata::from_details(&details).message())
        .number(3, u64::from(!ready(&details)))
        .number(
            4,
            engine::nanos(details["Created"].as_str().unwrap_or("")) as u64,
        )
        .message(5, &network);
    status = map_message(status, 7, &engine::map_label(&details, LABELS));
    status = map_message(status, 8, &engine::map_label(&details, ANNOTATIONS));
    Ok(Message::default().message(1, &status))
}

/// ListPodSandbox with its filter: ID prefix, state and labels.
pub(super) fn list(engine: &Engine, input: &[u8]) -> Result<Message> {
    let filter = Fields::parse(input)?.message(1)?;
    let wanted_id = filter.text(1);
    let state = filter.message(2)?;
    let wanted_state = filter.has(2).then(|| state.number(1));
    let selector = filter.map(3)?;
    let mut reply = Message::default();
    for details in engine.all("sandbox")? {
        let id = details["Id"].as_str().unwrap_or_default();
        let labels = engine::map_label(&details, LABELS);
        let state = u64::from(!ready(&details));
        if !id.starts_with(&wanted_id)
            || wanted_state.is_some_and(|s| s != state)
            || selector.iter().any(|(k, v)| labels.get(k) != Some(v))
        {
            continue;
        }
        let mut item = Message::default()
            .bytes(1, id.as_bytes())
            .message(2, &Metadata::from_details(&details).message())
            .number(3, state)
            .number(
                4,
                engine::nanos(details["Created"].as_str().unwrap_or("")) as u64,
            );
        item = map_message(item, 5, &labels);
        item = map_message(item, 6, &engine::map_label(&details, ANNOTATIONS));
        reply = reply.message(1, &item);
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(network: u64) -> Fields {
        let namespaces = Message::default().number(1, network);
        let linux = Message::default().message(2, &Message::default().message(1, &namespaces));
        let port = Message::default().number(2, 80).number(3, 28080);
        let dns = Message::default()
            .bytes(1, b"10.0.0.10")
            .bytes(2, b"svc.local");
        let metadata = Message::default()
            .bytes(1, b"web")
            .bytes(2, b"u1")
            .bytes(3, b"default");
        let frame = Message::default()
            .message(1, &metadata)
            .bytes(2, b"web-host")
            .bytes(3, b"/var/log/pods/x")
            .message(4, &dns)
            .message(5, &port)
            .entry(6, "app", b"web")
            .message(8, &linux)
            .framed();
        Fields::parse(&frame[5..]).unwrap()
    }

    #[test]
    fn sandboxes_map_to_engine_containers() {
        let fields = config(0);
        let metadata = Metadata::read(&fields.message(1).unwrap());
        let body = sandbox_body(&fields, &metadata).unwrap();
        assert_eq!(body["Image"], PAUSE);
        assert_eq!(body["Hostname"], "web-host");
        assert_eq!(body["HostConfig"]["NetworkMode"], "bridge");
        assert_eq!(
            body["HostConfig"]["PortBindings"]["80/tcp"][0]["HostPort"],
            "28080"
        );
        assert_eq!(body["HostConfig"]["Dns"][0], "10.0.0.10");
        assert_eq!(body["Labels"][KIND], "sandbox");
        assert_eq!(body["Labels"][engine::LOG], "/var/log/pods/x");
        let labels: BTreeMap<String, String> =
            serde_json::from_str(body["Labels"][LABELS].as_str().unwrap()).unwrap();
        assert_eq!(labels["app"], "web");

        let host = sandbox_body(&config(NODE), &metadata).unwrap();
        assert_eq!(host["HostConfig"]["NetworkMode"], "host");
        assert!(host.get("Hostname").is_none());
        assert!(host["HostConfig"].get("PortBindings").is_none());
    }
}

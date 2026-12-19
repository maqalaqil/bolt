//! The containers of a pod. Each is a Bolt container that joins the network
//! of its pod's sandbox; its output goes to the log file that the kubelet
//! named, in the CRI's log format.
use super::{
    engine::{self, Engine, ANNOTATIONS, IMAGE, KIND, LABELS, LOG, SANDBOX},
    fields::Fields,
    images, logs,
};
use crate::api::grpc::wire::Message;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};

const CREATED: u64 = 0;
const RUNNING: u64 = 1;
const EXITED: u64 = 2;
const UNKNOWN: u64 = 3;

/// An `int64` sent as a varint: negative numbers arrive as large ones.
fn signed(number: u64) -> i64 {
    number as i64
}

fn metadata(fields: &Fields) -> Value {
    json!({"name": fields.text(1), "attempt": fields.number(2)})
}

fn metadata_message(details: &Value) -> Message {
    let value: Value =
        serde_json::from_str(engine::label(details, engine::METADATA)).unwrap_or_default();
    Message::default()
        .bytes(1, value["name"].as_str().unwrap_or_default().as_bytes())
        .number(2, value["attempt"].as_u64().unwrap_or_default())
}

/// The mounts of a container as Docker binds. Paths must be absolute.
fn binds(config: &Fields) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for mount in config.messages(7)? {
        let (inside, outside) = (mount.text(1), mount.text(2));
        if !inside.starts_with('/') || !outside.starts_with('/') {
            bail!("mount paths must be absolute: {outside:?} on {inside:?}");
        }
        let mut options = vec![if mount.flag(3) { "ro" } else { "rw" }];
        match mount.number(5) {
            1 => options.push("rslave"),
            2 => options.push("rshared"),
            _ => {}
        }
        out.push(format!("{outside}:{inside}:{}", options.join(",")));
    }
    Ok(out)
}

/// The Docker create body of one container from its ContainerConfig.
pub(super) fn body(sandbox: &str, config: &Fields, image: &str, log_path: &str) -> Result<Value> {
    let linux = config.message(15)?;
    let resources = linux.message(1)?;
    let security = linux.message(2)?;
    let capabilities = security.message(1)?;
    let env: Vec<String> = config
        .messages(6)?
        .iter()
        .map(|pair| format!("{}={}", pair.text(1), pair.text(2)))
        .collect();
    let mut labels = engine::labels(
        "container",
        &metadata(&config.message(1)?),
        &config.map(9)?,
        &config.map(10)?,
    );
    labels.insert(SANDBOX.into(), sandbox.into());
    labels.insert(LOG.into(), log_path.into());
    labels.insert(IMAGE.into(), config.message(2)?.text(1).into());
    let mut host = json!({
        "NetworkMode": format!("container:{sandbox}"),
        "Binds": binds(config)?,
        "Privileged": security.flag(2),
        "ReadonlyRootfs": security.flag(7),
        "CapAdd": capabilities.texts(1),
        "CapDrop": capabilities.texts(2),
        "RestartPolicy": {"Name": "no"},
    });
    for (field, key) in [
        (1, "CpuPeriod"),
        (2, "CpuQuota"),
        (3, "CpuShares"),
        (4, "Memory"),
    ] {
        let value = signed(resources.number(field));
        if value > 0 {
            host[key] = value.into();
        }
    }
    let mut body = json!({
        "Image": image,
        "Env": env,
        "Labels": labels,
        "Tty": config.flag(14),
        "OpenStdin": config.flag(12),
        "StdinOnce": config.flag(13),
        "HostConfig": host,
    });
    let (command, args) = (config.texts(3), config.texts(4));
    if !command.is_empty() {
        body["Entrypoint"] = json!(command);
    }
    if !args.is_empty() || !command.is_empty() {
        body["Cmd"] = json!(args);
    }
    let workdir = config.text(5);
    if !workdir.is_empty() {
        body["WorkingDir"] = workdir.into();
    }
    let user = security.message(5)?;
    let name = security.text(6);
    if security.has(5) {
        let group = security.message(12)?;
        body["User"] = match security.has(12) {
            true => format!("{}:{}", user.number(1), group.number(1)),
            false => user.number(1).to_string(),
        }
        .into();
    } else if !name.is_empty() {
        body["User"] = name.into();
    }
    let signal = config.number(18);
    if signal != 0 {
        body["StopSignal"] = signal.to_string().into();
    }
    Ok(body)
}

/// CreateContainer. The image must be in the store already: the kubelet
/// pulls before it creates.
pub(super) fn create(base: &Path, engine: &Engine, input: &[u8]) -> Result<Message> {
    let request = Fields::parse(input)?;
    let sandbox = request.text(1);
    let config = request.message(2)?;
    let pod = request.message(3)?;
    let details = engine
        .inspect(&sandbox)?
        .filter(|d| engine::label(d, KIND) == "sandbox")
        .with_context(|| format!("pod sandbox {sandbox} not found"))?;
    let wanted = config.message(2)?.text(1);
    let image = images::find(base, &wanted, &images::Sizes::default())?
        .with_context(|| format!("image {wanted} is not in the store; pull it first"))?;
    let reference = image.tags.first().cloned().unwrap_or(image.id.clone());
    let directory = engine::label(&details, LOG);
    let relative = config.text(11);
    let log_path = match (directory.is_empty(), relative.is_empty()) {
        (false, false) => Path::new(directory).join(&relative).display().to_string(),
        _ => String::new(),
    };
    let meta = config.message(1)?;
    let pod_meta = pod.message(1)?;
    let name = engine::safe_name(&[
        "k8s",
        &meta.text(1),
        &pod_meta.text(1),
        &pod_meta.text(3),
        &pod_meta.text(2),
        &meta.number(2).to_string(),
    ]);
    let id = engine.create(&name, &body(&sandbox, &config, &reference, &log_path)?)?;
    Ok(Message::default().bytes(1, id.as_bytes()))
}

fn container_id(input: &[u8]) -> Result<String> {
    Ok(Fields::parse(input)?.text(1))
}

fn find(engine: &Engine, id: &str) -> Result<Value> {
    engine
        .inspect(id)?
        .filter(|d| engine::label(d, KIND) == "container")
        .with_context(|| format!("container {id} not found"))
}

/// StartContainer, and the copy of its output into the kubelet's log file.
pub(super) fn start(engine: &Engine, logs: &Arc<logs::Copies>, input: &[u8]) -> Result<Message> {
    let id = container_id(input)?;
    let details = find(engine, &id)?;
    engine.start(&id)?;
    let path = engine::label(&details, LOG);
    if !path.is_empty() {
        logs.follow(&id, Path::new(path))?;
    }
    Ok(Message::default())
}

/// StopContainer; a stopped or removed container is fine.
pub(super) fn stop(engine: &Engine, input: &[u8]) -> Result<Message> {
    let request = Fields::parse(input)?;
    let id = request.text(1);
    if engine.inspect(&id)?.is_some() {
        engine.stop(&id, signed(request.number(2)))?;
    }
    Ok(Message::default())
}

/// RemoveContainer; idempotent, as the CRI asks.
pub(super) fn remove(engine: &Engine, input: &[u8]) -> Result<Message> {
    engine.remove(&container_id(input)?)?;
    Ok(Message::default())
}

fn state(details: &Value) -> u64 {
    let state = &details["State"];
    match state["Status"].as_str().unwrap_or_default() {
        "created" => CREATED,
        "running" | "paused" | "restarting" => RUNNING,
        "exited" | "dead" | "removing" => EXITED,
        _ => UNKNOWN,
    }
}

fn image_id(details: &Value) -> String {
    let id = details["Image"].as_str().unwrap_or_default();
    match id.starts_with("sha256:") || id.is_empty() {
        true => id.to_owned(),
        false => format!("sha256:{id}"),
    }
}

fn maps(mut message: Message, field: (u64, u64), details: &Value) -> Message {
    for (key, value) in engine::map_label(details, LABELS) {
        message = message.entry(field.0, &key, value.as_bytes());
    }
    for (key, value) in engine::map_label(details, ANNOTATIONS) {
        message = message.entry(field.1, &key, value.as_bytes());
    }
    message
}

fn created(details: &Value) -> u64 {
    engine::nanos(details["Created"].as_str().unwrap_or_default()) as u64
}

/// ContainerStatus. An unknown container is an error.
pub(super) fn status(engine: &Engine, input: &[u8]) -> Result<Message> {
    let id = container_id(input)?;
    let details = find(engine, &id)?;
    let state = state(&details);
    let raw = &details["State"];
    let exit = raw["ExitCode"].as_i64().unwrap_or_default();
    let reason = match state {
        EXITED if raw["OOMKilled"].as_bool() == Some(true) => "OOMKilled",
        EXITED if exit == 0 => "Completed",
        EXITED => "Error",
        _ => "",
    };
    let time = |key: &str| engine::nanos(raw[key].as_str().unwrap_or_default()) as u64;
    let image = Message::default().bytes(1, engine::label(&details, IMAGE).as_bytes());
    let mut status = Message::default()
        .bytes(1, id.as_bytes())
        .message(2, &metadata_message(&details))
        .number(3, state)
        .number(4, created(&details))
        .number(5, time("StartedAt"))
        .number(6, time("FinishedAt"))
        .number(7, exit as i32 as i64 as u64)
        .message(8, &image)
        .bytes(9, image_id(&details).as_bytes())
        .bytes(10, reason.as_bytes())
        .bytes(11, raw["Error"].as_str().unwrap_or_default().as_bytes());
    status = maps(status, (12, 13), &details);
    for mount in details["Mounts"].as_array().into_iter().flatten() {
        let item = Message::default()
            .bytes(
                1,
                mount["Destination"].as_str().unwrap_or_default().as_bytes(),
            )
            .bytes(2, mount["Source"].as_str().unwrap_or_default().as_bytes())
            .number(3, u64::from(mount["RW"].as_bool() == Some(false)));
        status = status.message(14, &item);
    }
    status = status
        .bytes(15, engine::label(&details, LOG).as_bytes())
        .bytes(17, image_id(&details).as_bytes());
    Ok(Message::default().message(1, &status))
}

/// ListContainers with its filter: ID prefix, state, pod and labels.
pub(super) fn list(engine: &Engine, input: &[u8]) -> Result<Message> {
    let filter = Fields::parse(input)?.message(1)?;
    let wanted_id = filter.text(1);
    let wanted_state = filter
        .has(2)
        .then(|| filter.message(2).map(|s| s.number(1)));
    let wanted_state = wanted_state.transpose()?;
    let wanted_pod = filter.text(3);
    let selector = filter.map(4)?;
    let mut reply = Message::default();
    for details in engine.all("container")? {
        let id = details["Id"].as_str().unwrap_or_default();
        let sandbox = engine::label(&details, SANDBOX);
        let labels: BTreeMap<_, _> = engine::map_label(&details, LABELS);
        let state = state(&details);
        if !id.starts_with(&wanted_id)
            || wanted_state.is_some_and(|s| s != state)
            || !sandbox.starts_with(&wanted_pod)
            || selector.iter().any(|(k, v)| labels.get(k) != Some(v))
        {
            continue;
        }
        let image = Message::default().bytes(1, engine::label(&details, IMAGE).as_bytes());
        let mut item = Message::default()
            .bytes(1, id.as_bytes())
            .bytes(2, sandbox.as_bytes())
            .message(3, &metadata_message(&details))
            .message(4, &image)
            .bytes(5, image_id(&details).as_bytes())
            .number(6, state)
            .number(7, created(&details));
        item = maps(item, (8, 9), &details);
        item = item.bytes(10, image_id(&details).as_bytes());
        reply = reply.message(1, &item);
    }
    Ok(reply)
}

/// ExecSync: run a command to its end and return its output.
pub(super) fn exec_sync(engine: &Engine, input: &[u8]) -> Result<Message> {
    let request = Fields::parse(input)?;
    let id = request.text(1);
    find(engine, &id)?;
    let seconds = signed(request.number(3));
    let timeout = (seconds > 0).then(|| Duration::from_secs(seconds as u64));
    let (stdout, stderr, code) = engine.exec(&id, &request.texts(2), timeout)?;
    Ok(Message::default()
        .bytes(1, &stdout)
        .bytes(2, &stderr)
        .number(3, code as i64 as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Fields {
        let resources = Message::default().number(2, 50_000).number(4, 64 << 20);
        let capabilities = Message::default().bytes(1, b"NET_ADMIN").bytes(2, b"ALL");
        let security = Message::default()
            .message(1, &capabilities)
            .message(5, &Message::default().number(1, 1000))
            .number(7, 1);
        let linux = Message::default()
            .message(1, &resources)
            .message(2, &security);
        let mount = Message::default()
            .bytes(1, b"/data")
            .bytes(2, b"/srv/data")
            .number(3, 1);
        let env = Message::default().bytes(1, b"A").bytes(2, b"1");
        let frame = Message::default()
            .message(1, &Message::default().bytes(1, b"web").number(2, 3))
            .message(2, &Message::default().bytes(1, b"nginx:1.29"))
            .bytes(3, b"/bin/sh")
            .bytes(4, b"-c")
            .bytes(4, b"echo hi")
            .bytes(5, b"/work")
            .message(6, &env)
            .message(7, &mount)
            .entry(9, "io.kubernetes.container.name", b"web")
            .bytes(11, b"web/3.log")
            .message(15, &linux)
            .framed();
        Fields::parse(&frame[5..]).unwrap()
    }

    #[test]
    fn container_configs_map_to_engine_containers() {
        let body = body(
            "pod1",
            &config(),
            "docker.io/library/nginx:1.29",
            "/logs/web/3.log",
        )
        .unwrap();
        assert_eq!(body["Image"], "docker.io/library/nginx:1.29");
        assert_eq!(body["Entrypoint"], json!(["/bin/sh"]));
        assert_eq!(body["Cmd"], json!(["-c", "echo hi"]));
        assert_eq!(body["WorkingDir"], "/work");
        assert_eq!(body["Env"], json!(["A=1"]));
        assert_eq!(body["User"], "1000");
        let host = &body["HostConfig"];
        assert_eq!(host["NetworkMode"], "container:pod1");
        assert_eq!(host["Binds"], json!(["/srv/data:/data:ro"]));
        assert_eq!(host["ReadonlyRootfs"], true);
        assert_eq!(host["CapAdd"], json!(["NET_ADMIN"]));
        assert_eq!(host["CapDrop"], json!(["ALL"]));
        assert_eq!(
            (host["CpuQuota"].as_i64(), host["Memory"].as_i64()),
            (Some(50_000), Some(64 << 20))
        );
        assert!(host.get("CpuShares").is_none());
        assert_eq!(body["Labels"][SANDBOX], "pod1");
        assert_eq!(body["Labels"][LOG], "/logs/web/3.log");
        assert_eq!(body["Labels"][IMAGE], "nginx:1.29");
    }

    #[test]
    fn relative_mounts_and_states_are_handled() {
        let mount = Message::default().bytes(1, b"data").bytes(2, b"/srv");
        let frame = Message::default().message(7, &mount).framed();
        assert!(binds(&Fields::parse(&frame[5..]).unwrap()).is_err());
        let with = |status: &str| json!({"State": {"Status": status}});
        assert_eq!(state(&with("created")), CREATED);
        assert_eq!(state(&with("running")), RUNNING);
        assert_eq!(state(&with("exited")), EXITED);
        assert_eq!(state(&with("other")), UNKNOWN);
        assert_eq!(image_id(&json!({"Image": "abc"})), "sha256:abc");
        assert_eq!(signed(u64::MAX), -1);
    }
}

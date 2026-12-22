//! Docker clients send many fields that keep Docker's defaults. Remove them
//! before the strict parser runs. A field with any other value stays and is
//! either supported or rejected by name, so no setting is silently lost.
use super::filters;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};

/// What an unset field of each type looks like. Go clients send the zero
/// value, others send null or leave the field out.
enum Unset {
    Null,
    Flag,
    Count,
    Text,
    List,
    Map,
    /// An object with a fixed set of fields, all of them unset.
    Record,
    Any(&'static [&'static str]),
}

impl Unset {
    fn matches(&self, value: &Value) -> bool {
        value.is_null()
            || match self {
                Self::Null => false,
                Self::Flag => value == &Value::Bool(false),
                Self::Count => value == 0,
                Self::Text => value == "",
                Self::List => value.as_array().is_some_and(Vec::is_empty),
                Self::Map => value.as_object().is_some_and(Map::is_empty),
                Self::Record => value
                    .as_object()
                    .is_some_and(|fields| fields.values().all(zero)),
                Self::Any(names) => value.as_str().is_some_and(|s| names.contains(&s)),
            }
    }
}

fn zero(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(flag) => !flag,
        Value::Number(_) => value == 0,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.is_empty(),
    }
}

/// Container configuration of API v1.24 to v1.5x. Cmd and Entrypoint keep an
/// empty array, which differs from null. A stop timeout of zero is a setting.
fn unset(key: &str, value: &Value) -> bool {
    match key {
        "Cmd" | "Entrypoint" | "StopTimeout" => Unset::Null,
        "AttachStdin" | "AttachStdout" | "AttachStderr" | "OpenStdin" | "StdinOnce" | "Tty"
        | "ArgsEscaped" | "NetworkDisabled" => Unset::Flag,
        "Hostname" | "Domainname" | "User" | "WorkingDir" | "StopSignal" | "MacAddress" => {
            Unset::Text
        }
        // VolumesFrom belongs in HostConfig. Dockerode still adds it here.
        // docker-java (Testcontainers for Java) still sends the obsolete
        // PortSpecs, which Docker ignores.
        "Env" | "OnBuild" | "Shell" | "VolumesFrom" | "PortSpecs" => Unset::List,
        "ExposedPorts" | "Volumes" | "Labels" => Unset::Map,
        "Healthcheck" | "NetworkingConfig" => Unset::Record,
        _ => return false,
    }
    .matches(value)
}

pub(super) fn host_unset(key: &str, value: &Value) -> bool {
    match key {
        "AutoRemove" | "Privileged" | "PublishAllPorts" | "ReadonlyRootfs" | "OomKillDisable"
        | "Init" => Unset::Flag,
        "PidsLimit" | "MemorySwappiness" if value == -1 => return true,
        "OomScoreAdj" | "ShmSize" | "CpuShares" | "Memory" | "NanoCpus" | "BlkioWeight"
        | "CpuPeriod" | "CpuQuota" | "CpuRealtimePeriod" | "CpuRealtimeRuntime"
        | "MemoryReservation" | "MemorySwap" | "KernelMemory" | "KernelMemoryTCP" | "PidsLimit"
        | "CpuCount" | "CpuPercent" | "IOMaximumIOps" | "IOMaximumBandwidth" | "DiskQuota" => {
            Unset::Count
        }
        "MemorySwappiness" => Unset::Null,
        // The client writes this file itself.
        "ContainerIDFile" => return value.is_null() || value.is_string(),
        "VolumeDriver" | "CgroupnsMode" | "Cgroup" | "PidMode" | "UTSMode" | "UsernsMode"
        | "CgroupParent" | "CpusetCpus" | "CpusetMems" | "Runtime" => Unset::Text,
        // Every container has an IPC namespace of its own.
        "IpcMode" => Unset::Any(&["", "private"]),
        "Isolation" => Unset::Any(&["", "default"]),
        "Binds"
        | "Mounts"
        | "VolumesFrom"
        | "CapAdd"
        | "CapDrop"
        | "Dns"
        | "DnsOptions"
        | "DnsSearch"
        | "ExtraHosts"
        | "GroupAdd"
        | "Links"
        | "SecurityOpt"
        | "BlkioWeightDevice"
        | "BlkioDeviceReadBps"
        | "BlkioDeviceWriteBps"
        | "BlkioDeviceReadIOps"
        | "BlkioDeviceWriteIOps"
        | "Devices"
        | "DeviceCgroupRules"
        | "DeviceRequests"
        | "Ulimits"
        // docker-java still sends the long removed LXC options.
        | "LxcConf" => Unset::List,
        // An empty list here removes Docker's protections, as null does not.
        "MaskedPaths" | "ReadonlyPaths" => Unset::Null,
        "PortBindings" | "Tmpfs" | "Sysctls" | "StorageOpt" | "Annotations" => Unset::Map,
        "LogConfig" => {
            return Unset::Record.matches(value)
                || (value["Type"] == "json-file" && zero(&value["Config"]))
        }
        "RestartPolicy" => {
            return Unset::Record.matches(value)
                || (value["Name"] == "no" && zero(&value["MaximumRetryCount"]))
        }
        _ => return false,
    }
    .matches(value)
}

/// Leave only settings that differ from Docker's defaults. The network mode
/// is always present afterwards: "default" if the client did not choose one.
pub(super) fn strip_defaults(body: &mut Value) -> Result<()> {
    let fields = body.as_object_mut().context("expected JSON object")?;
    fields.retain(|key, value| !unset(key, value));
    // Dockerode repeats the query's name here. create_query compares them.
    fields.remove("name");
    let host = fields
        .entry("HostConfig")
        .and_modify(|v| {
            if v.is_null() {
                *v = json!({});
            }
        })
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("HostConfig must be an object")?;
    host.retain(|key, value| !host_unset(key, value));
    let mode = host.entry("NetworkMode").or_insert(Value::Null);
    if mode.is_null() || mode == "" {
        *mode = json!("default");
    }
    // ConsoleSize reports the client's window even without a terminal.
    let console = host.get("ConsoleSize");
    if console.is_some_and(|size| size.is_null() || (size == &json!([0, 0]))) {
        host.remove("ConsoleSize");
    }
    if *host.get("NetworkMode").unwrap() == "default" {
        // The CLI describes the endpoint of the default network as well.
        let empty = fields
            .get("NetworkingConfig")
            .and_then(|v| v["EndpointsConfig"].as_object())
            .is_some_and(|e| {
                e.len() == 1 && e.get("default").is_some_and(|v| Unset::Record.matches(v))
            });
        if empty {
            fields.remove("NetworkingConfig");
        }
    }
    Ok(())
}

/// Docker reads only the name and platform here. Dockerode repeats the whole
/// body in the query, so skip a parameter that the body also contains.
pub(super) fn create_query(query: &str, body: &[u8]) -> Result<Option<Box<str>>> {
    let (mut name, mut platform) = (None, None);
    let mut sent: Option<Value> = None;
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').context("expected key=value")?;
        let slot = match key {
            "name" => &mut name,
            "platform" => &mut platform,
            _ => {
                if sent.is_none() {
                    sent = Some(serde_json::from_slice(body)?);
                }
                ensure!(
                    sent.as_ref().is_some_and(|v| v.get(key).is_some()),
                    "unsupported create query option {key:?}"
                );
                continue;
            }
        };
        ensure!(slot.replace(value).is_none(), "duplicate query option");
    }
    if let Some(value) = platform {
        native_platform(&filters::decode_query_value(value)?)?;
    }
    let name = name
        .filter(|name| !name.is_empty())
        .map(super::container_name)
        .transpose()?;
    // Parse again only for a client that names its container in the body.
    if body.windows(6).any(|w| w == b"\"name\"") {
        let value = match sent {
            Some(value) => value,
            None => serde_json::from_slice(body)?,
        };
        if let Some(repeated) = value.get("name") {
            ensure!(
                repeated.as_str().map(|s| s.trim_start_matches('/')) == name.as_deref(),
                "the container name belongs in the query"
            );
        }
    }
    Ok(name)
}

/// Dockerode posts the options of every request as a body too. Bolt reads
/// them from the query, so the body must not say anything else.
pub(super) fn repeats_query(body: &[u8], query: &str) -> Result<bool> {
    let Ok(Value::Object(fields)) = serde_json::from_slice(body) else {
        return Ok(false);
    };
    let args = super::query_args(query)?;
    for (key, value) in &fields {
        let text = match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        let Some(sent) = args.get(key.as_str()) else {
            return Ok(false);
        };
        if filters::decode_query_value(sent)? != text {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Images are stored for the host's architecture only.
fn native_platform(platform: &str) -> Result<()> {
    let native: &[&str] = if cfg!(target_arch = "aarch64") {
        &["linux", "linux/arm64", "linux/arm64/v8", "linux/aarch64"]
    } else {
        &["linux", "linux/amd64", "linux/x86_64"]
    };
    ensure!(
        platform.is_empty() || native.contains(&platform),
        "unsupported platform {platform:?}, this host runs {}",
        native[1]
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::parse_create;

    /// Requests recorded from real clients, with only the image, command and
    /// labels shortened.
    const CLIENTS: [(&str, &str); 8] = [
        (
            "cli",
            include_str!("../../tests/api/clients/docker-cli.json"),
        ),
        (
            "cli in a terminal",
            include_str!("../../tests/api/clients/docker-cli-terminal.json"),
        ),
        (
            "compose",
            include_str!("../../tests/api/clients/docker-compose.json"),
        ),
        (
            "python",
            include_str!("../../tests/api/clients/docker-py.json"),
        ),
        (
            "dockerode",
            include_str!("../../tests/api/clients/dockerode.json"),
        ),
        ("go", include_str!("../../tests/api/clients/docker-go.json")),
        (
            "testcontainers",
            include_str!("../../tests/api/clients/testcontainers-node.json"),
        ),
        (
            "testcontainers for java",
            include_str!("../../tests/api/clients/testcontainers-java.json"),
        ),
    ];

    fn client(name: &str) -> Value {
        let (_, body) = CLIENTS.iter().find(|(n, _)| *n == name).unwrap();
        let mut body: Value = serde_json::from_str(body).unwrap();
        if body["HostConfig"]["NetworkMode"] != "none" {
            body["HostConfig"]["NetworkMode"] = json!("none");
            body.as_object_mut().unwrap().remove("NetworkingConfig");
        }
        body
    }

    type Created = (String, crate::runtime::Job, crate::api::CreateOptions);

    fn refusal(result: Result<Created>) -> String {
        result.err().expect("expected an error").to_string()
    }

    fn parse(body: &Value) -> Result<Created> {
        parse_create(body.to_string().as_bytes())
    }

    #[test]
    fn recorded_clients_keep_only_what_they_chose() {
        for (name, body) in CLIENTS {
            let mut body: Value = serde_json::from_str(body).unwrap();
            let chosen = body["HostConfig"]["NetworkMode"].as_str() == Some("none");
            strip_defaults(&mut body).unwrap();
            let mode = if chosen { "none" } else { "default" };
            assert_eq!(body["HostConfig"]["NetworkMode"], mode, "{name}");
            assert!(body.get("NetworkingConfig").is_none(), "{name}");
            let (tag, job, _) = parse(&client(name)).unwrap();
            assert_eq!(
                (tag.as_str(), &job.args[..]),
                ("demo", &["true".into()][..])
            );
            assert!(job.limits.settings().unwrap().is_empty() && job.cwd.is_empty());
        }
    }

    #[test]
    fn compose_resource_controls_reach_cgroups_and_inspect() -> Result<()> {
        let mut body = client("compose");
        let controls = json!({
            "Memory":64 << 20, "MemorySwap":96 << 20,
            "CpuQuota":25000, "CpuPeriod":50000, "CpuShares":2, "CpusetCpus":"0-1"
        });
        for (field, value) in controls.as_object().unwrap() {
            body["HostConfig"][field] = value.clone();
        }
        let (_, job, _) = parse(&body)?;
        let settings = job.limits.settings()?;
        for (file, expected) in [
            ("cpu.max", "25000 50000"),
            ("cpu.weight", "1"),
            ("cpuset.cpus", "0-1"),
            ("memory.max", "67108864"),
            ("memory.swap.max", "33554432"),
        ] {
            let entry = settings.iter().find(|s| s.file == file).unwrap();
            assert_eq!(entry.value, expected, "{file}");
        }
        let mut shown = Map::new();
        job.limits.describe(&mut shown);
        for (field, value) in controls.as_object().unwrap() {
            assert_eq!(shown.get(field), Some(value), "{field}");
        }
        assert_eq!(shown["NanoCpus"], 0);
        Ok(())
    }

    #[test]
    fn compose_quota_without_a_period_stays_in_microseconds() -> Result<()> {
        let mut body = client("compose");
        for quota in [25000_u64, 2_000_000_000_000_000] {
            body["HostConfig"]["CpuQuota"] = json!(quota);
            let (_, job, _) = parse(&body)?;
            let mut shown = Map::new();
            job.limits.describe(&mut shown);
            assert_eq!(shown["CpuQuota"], quota);
            assert_eq!(shown["CpuPeriod"], 100000);
            assert_eq!(shown["NanoCpus"], 0);
        }
        body["HostConfig"]["CpuQuota"] = json!(-1);
        assert!(parse(&body)?.1.limits.settings()?.is_empty());
        body["HostConfig"]["NanoCpus"] = json!(500_000_000);
        assert!(parse(&body).is_err());
        body["HostConfig"]["NanoCpus"] = json!(0);
        body["HostConfig"]["CpuQuota"] = json!(-2);
        assert!(parse(&body).is_err());
        Ok(())
    }

    #[test]
    fn every_known_field_may_be_null() {
        let cli = client("cli");
        for (host, fields) in [(false, &cli), (true, &cli["HostConfig"])] {
            for key in fields.as_object().unwrap().keys() {
                if matches!(key.as_str(), "Image" | "NetworkMode" | "HostConfig") {
                    continue;
                }
                let mut body = cli.clone();
                let target = if host {
                    &mut body["HostConfig"]
                } else {
                    &mut body
                };
                target[key] = Value::Null;
                assert!(parse(&body).is_ok(), "{key}");
            }
        }
    }

    #[test]
    fn settings_bolt_cannot_honor_are_named_in_the_error() {
        for base in ["cli", "compose", "python", "go"] {
            for (key, value) in [
                ("Devices", json!([{"PathOnHost":"/dev/fuse"}])),
                ("MemorySwappiness", json!(30)),
                ("MemorySwappiness", json!(0)),
                ("IpcMode", json!("host")),
                ("PidMode", json!("host")),
                ("MaskedPaths", json!([])),
                ("OomKillDisable", json!(true)),
                ("Memory", json!(false)),
                ("Unknown", json!(null)),
                ("Unknown", json!(false)),
            ] {
                let mut bad = client(base);
                bad["HostConfig"][key] = value;
                let error = refusal(parse(&bad));
                assert!(error.contains(key), "{base}: {error}");
            }
            for (key, value) in [("NetworkDisabled", json!(true)), ("Other", json!(null))] {
                let mut bad = client(base);
                bad[key] = value;
                let error = refusal(parse(&bad));
                assert!(error.contains(key), "{base}: {error}");
            }
        }
    }

    #[test]
    fn malformed_settings_are_rejected() {
        for (key, value) in [
            ("NetworkMode", json!("ns:/proc/1/ns/net")),
            ("ExtraHosts", json!(["host:nowhere"])),
            ("Privileged", json!("true")),
            ("Binds", json!(["/src:/dst:shared"])),
            ("CapAdd", json!(["NET"])),
            ("Mounts", json!([{"Type":"cluster","Target":"/tmp"}])),
            (
                "Mounts",
                json!([{"Type":"tmpfs","Source":"x","Target":"/tmp"}]),
            ),
            ("Memory", json!(1)),
            ("PidsLimit", json!(-2)),
            ("SecurityOpt", json!(["foo"])),
            ("ConsoleSize", json!([1])),
            ("ContainerIDFile", json!(1)),
        ] {
            let mut bad = client("cli");
            bad["HostConfig"][key] = value;
            assert!(parse(&bad).is_err(), "{key}");
        }
        for (key, value) in [
            ("Volumes", json!({"state":{}})),
            ("Healthcheck", json!({"Test":["true"]})),
            ("Domainname", json!("a b")),
            ("MacAddress", json!("02:42:ac:11:00:02")),
            ("AttachStdin", json!(true)),
            ("AttachStdout", json!(1)),
            ("AttachStderr", json!("true")),
            ("User", json!("a:b:c")),
            ("Entrypoint", json!("test")),
            ("NetworkingConfig", json!({"EndpointsConfig":{"net":{}}})),
            ("NetworkingConfig", json!([1])),
            ("HostConfig", json!([])),
        ] {
            let mut bad = client("cli");
            bad[key] = value;
            assert!(parse(&bad).is_err(), "{key}");
        }
    }

    #[test]
    fn default_network_has_one_spelling() {
        let endpoint = client_default_endpoint();
        for host in [
            json!(null),
            json!({}),
            json!({"NetworkMode":null}),
            json!({"NetworkMode":""}),
            json!({"NetworkMode":"default"}),
        ] {
            let mut body = json!({"Image":"demo","HostConfig":host,"NetworkingConfig":endpoint});
            strip_defaults(&mut body).unwrap();
            assert_eq!(
                body,
                json!({"Image":"demo","HostConfig":{"NetworkMode":"default"}})
            );
        }
        let mut body = json!({"Image":"demo"});
        strip_defaults(&mut body).unwrap();
        let (_, _, options) = parse(&body).unwrap();
        assert!(options.ports.is_some(), "not on the default bridge");
        // An alias on the default network is a setting.
        let mut body =
            json!({"NetworkingConfig":{"EndpointsConfig":{"default":{"Aliases":["a"]}}}});
        strip_defaults(&mut body).unwrap();
        assert!(body.get("NetworkingConfig").is_some());
    }

    fn client_default_endpoint() -> Value {
        let body: Value = serde_json::from_str(CLIENTS[0].1).unwrap();
        assert!(body["NetworkingConfig"]["EndpointsConfig"]["default"].is_object());
        body["NetworkingConfig"].clone()
    }

    #[test]
    fn bodies_may_only_repeat_the_query() {
        for (body, query) in [
            ("{}", ""),
            (r#"{"t":0}"#, "t=0"),
            (
                r#"{"signal":"SIGTERM","stream":true}"#,
                "stream=true&signal=SIGTERM",
            ),
        ] {
            assert!(repeats_query(body.as_bytes(), query).unwrap(), "{body}");
        }
        for (body, query) in [
            (r#"{"t":0}"#, ""),
            (r#"{"t":0}"#, "t=1"),
            ("[]", ""),
            ("x", ""),
        ] {
            assert!(!repeats_query(body.as_bytes(), query).unwrap(), "{body}");
        }
    }

    #[test]
    fn create_query_takes_a_name_and_the_native_platform() {
        let body = br#"{"Image":"demo","Cmd":["a"]}"#;
        let query = |q: &str| create_query(q, body);
        for (q, name) in [
            ("", None),
            ("name=", None),
            ("name=web&platform=", Some("web")),
            ("name=%2Fweb&platform=linux", Some("web")),
            ("Image=demo&Cmd=a&Cmd=b&name=web", Some("web")),
        ] {
            assert_eq!(query(q).unwrap().as_deref(), name, "{q}");
        }
        let repeated = br#"{"Image":"demo","name":"web"}"#;
        let name = create_query("Image=demo&name=web", repeated).unwrap();
        assert_eq!(name.as_deref(), Some("web"));
        let native = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "amd64"
        };
        let other = if cfg!(target_arch = "aarch64") {
            "amd64"
        } else {
            "arm64"
        };
        assert!(query(&format!("platform=linux%2F{native}")).is_ok());
        for q in [
            &format!("platform=linux%2F{other}"),
            "platform=windows",
            "name=web&name=api",
            "Missing=1",
            "name",
        ] {
            assert!(query(q).is_err(), "{q}");
        }
        for q in ["", "name=api"] {
            let error = create_query(q, repeated).unwrap_err().to_string();
            assert!(error.contains("query"), "{error}");
        }
    }

    #[test]
    fn defaults_preserve_command_intent() {
        let mut create = client("cli");
        let parse = |v: &Value| parse(v).unwrap().1;
        for cmd in [Value::Null, json!([])] {
            create["Cmd"] = cmd;
            let job = parse(&create);
            assert!(job.args.is_empty() && job.entrypoint.is_none());
            assert!(job.cwd.is_empty());
        }
        create["Entrypoint"] = json!(["/bin/echo", "-n"]);
        let job = parse(&create);
        assert_eq!(job.entrypoint.unwrap(), ["/bin/echo", "-n"]);
        assert!(job.args.is_empty());
        create["Entrypoint"] = json!([""]);
        create["Cmd"] = json!(["/bin/true"]);
        let job = parse(&create);
        assert!(job.entrypoint.unwrap().is_empty());
        assert_eq!(job.args, ["/bin/true"]);
    }
}

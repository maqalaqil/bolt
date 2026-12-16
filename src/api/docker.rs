//! The Docker CLI sends many explicit default values on run and create.
//! Strip only recognized defaults in that envelope, then use the same strict
//! parser as other callers. A non-default field never silently disappears.
use serde_json::{json, Value};
use std::sync::OnceLock;

fn defaults() -> &'static Value {
    static ALLOWED: OnceLock<Value> = OnceLock::new();
    ALLOWED.get_or_init(|| {
        serde_json::from_str(include_str!("detached-defaults.json")).expect("valid Docker defaults")
    })
}

pub(super) fn strip_defaults(body: &mut Value) {
    if !body["AttachStdout"].is_boolean()
        || !body["AttachStderr"].is_boolean()
        || !body["AttachStdin"].is_boolean()
        || !body["Tty"].is_boolean()
    {
        return;
    }
    let allowed = defaults();
    // Compose omits endpoint configuration for explicit modes, and
    // represents unset values differently from docker run. Never infer a
    // network mode or drop nonempty settings from either client.
    // A named internal network carries a nonempty endpoint. ports::Config
    // validates every field before the mode is resolved against this daemon.
    let endpoint = body["NetworkingConfig"]["EndpointsConfig"]
        .as_object()
        .is_some_and(|e| !e.is_empty());
    let compose = (body.get("NetworkingConfig").is_none() || endpoint)
        && body["HostConfig"]["NetworkMode"].is_string()
        && body["HostConfig"]["LogConfig"] == json!({"Type":"","Config":null});
    if !compose
        && ((!endpoint && body["NetworkingConfig"] != allowed["NetworkingConfig"])
            || body["HostConfig"]["LogConfig"] != allowed["HostConfig"]["LogConfig"])
    {
        return;
    }
    if compose && body["Volumes"].is_null() {
        body.as_object_mut().unwrap().remove("Volumes");
    }
    let Some(host) = body.get_mut("HostConfig").and_then(Value::as_object_mut) else {
        return;
    };
    // Docker 28 and 29 serialize these empty lists differently.
    for key in ["Dns", "DnsOptions", "DnsSearch", "Ulimits"] {
        if host
            .get(key)
            .is_some_and(|v| v.is_null() || v.as_array().is_some_and(Vec::is_empty))
        {
            host.remove(key);
        }
    }
    if compose {
        host.remove("LogConfig");
        for key in [
            "BlkioWeightDevice",
            "BlkioDeviceReadBps",
            "BlkioDeviceWriteBps",
            "BlkioDeviceReadIOps",
            "BlkioDeviceWriteIOps",
            "Devices",
            "MemorySwappiness",
            "PidsLimit",
        ] {
            if host.get(key).is_some_and(Value::is_null) {
                host.remove(key);
            }
        }
        if host
            .get("ExtraHosts")
            .is_some_and(|v| v.as_array().is_some_and(Vec::is_empty))
        {
            host.remove("ExtraHosts");
        }
        if host.get("RestartPolicy") == Some(&json!({"Name":"","MaximumRetryCount":0})) {
            host.remove("RestartPolicy");
        }
    }
    host.retain(|key, value| allowed["HostConfig"].get(key) != Some(value));
    body.as_object_mut()
        .unwrap()
        .retain(|key, value| key == "HostConfig" || allowed.get(key) != Some(value));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::parse_create;

    #[test]
    fn compose_defaults_require_an_explicit_supported_network() {
        let mut create = defaults().clone();
        create.as_object_mut().unwrap().remove("NetworkingConfig");
        create["Image"] = json!("local:demo");
        create["Cmd"] = json!(["sleep", "60"]);
        create["Volumes"] = Value::Null;
        create["AttachStdout"] = json!(true);
        create["AttachStderr"] = json!(true);
        let host = &mut create["HostConfig"];
        host["NetworkMode"] = json!("none");
        host["LogConfig"] = json!({"Type":"","Config":null});
        host["ExtraHosts"] = json!([]);
        host["RestartPolicy"] = json!({"Name":"","MaximumRetryCount":0});
        for key in [
            "Devices",
            "BlkioDeviceReadBps",
            "MemorySwappiness",
            "PidsLimit",
        ] {
            host[key] = Value::Null;
        }
        let parse = |v: &Value| parse_create(v.to_string().as_bytes());
        assert_eq!(parse(&create).unwrap().2.attach, [true, true]);
        let mut web = create.clone();
        web["HostConfig"]["NetworkMode"] = json!("bolt-loopback");
        web["HostConfig"]["PortBindings"] =
            json!({"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":""}]});
        assert!(parse(&web).is_ok());
        web["HostConfig"]["PortBindings"]["8080/tcp"][0]["HostIp"] = json!("example.test");
        assert!(parse(&web).is_err());
        web["HostConfig"]["NetworkMode"] = json!("none");
        web["HostConfig"]["PortBindings"]["8080/tcp"][0]["HostIp"] = json!("127.0.0.1");
        assert!(parse(&web).is_err());
        for (key, value) in [
            ("NetworkMode", json!("ns:/proc/1/ns/net")),
            (
                "RestartPolicy",
                json!({"Name":"always","MaximumRetryCount":0}),
            ),
            ("LogConfig", json!({"Type":"local","Config":null})),
            ("Devices", json!([{}])),
            ("MemorySwappiness", json!(30)),
            ("ExtraHosts", json!(["host:nowhere"])),
            ("Privileged", json!("true")),
            ("Unknown", Value::Null),
        ] {
            let mut bad = create.clone();
            bad["HostConfig"][key] = value;
            assert!(parse(&bad).is_err(), "{key}");
        }
        for (key, value) in [
            ("User", json!("-1")),
            ("Volumes", json!({"/state":{}})),
            ("NetworkingConfig", json!({"EndpointsConfig":{"net":{}}})),
        ] {
            let mut bad = create.clone();
            bad[key] = value;
            assert!(parse(&bad).is_err(), "{key}");
        }
    }

    #[test]
    fn only_inert_docker_defaults_are_accepted() {
        let mut create = defaults().clone();
        create["Image"] = json!("demo");
        create["Cmd"] = json!(["/bin/true"]);
        create["HostConfig"]["NetworkMode"] = json!("none");
        let parse = |v: &Value| parse_create(v.to_string().as_bytes());
        assert!(parse(&create).is_ok());
        for value in [
            Value::Null,
            json!({}),
            json!({"com.docker.compose.project":"demo"}),
        ] {
            let mut body = create.clone();
            body["Labels"] = value.clone();
            let labels = parse(&body).unwrap().2.labels;
            assert_eq!(
                json!(labels.map()),
                if value.is_null() { json!({}) } else { value }
            );
        }
        let mut foreground = create.clone();
        foreground["AttachStdout"] = json!(true);
        assert_eq!(parse(&foreground).unwrap().2.attach, [true, false]);
        for (key, value) in [
            ("NetworkMode", json!("ns:/proc/1/ns/net")),
            ("Privileged", json!("true")),
            ("Binds", json!(["/src:/dst:shared"])),
            ("CapAdd", json!(["NET"])),
            ("Mounts", json!([{"Type":"tmpfs","Target":"/tmp"}])),
            ("Memory", json!(1)),
            ("Memory", json!(null)),
            ("PidsLimit", json!(-1)),
            ("SecurityOpt", json!(["foo"])),
            ("Unknown", json!(false)),
        ] {
            let mut bad = create.clone();
            bad["HostConfig"][key] = value;
            assert!(parse(&bad).is_err(), "{key}");
        }
        for (key, value) in [
            ("AttachStdin", json!(true)),
            ("AttachStdout", json!(1)),
            ("AttachStderr", json!("true")),
            ("User", json!("a:b:c")),
            ("Entrypoint", json!("test")),
            ("NetworkingConfig", json!([1])),
            ("Other", json!(null)),
        ] {
            let mut bad = create.clone();
            bad[key] = value;
            assert!(parse(&bad).is_err(), "{key}");
        }
    }

    #[test]
    fn detached_defaults_preserve_command_intent() {
        let mut create = defaults().clone();
        create["Image"] = json!("demo");
        create["HostConfig"]["NetworkMode"] = json!("none");
        let parse = |v: &Value| parse_create(v.to_string().as_bytes()).unwrap().1;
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

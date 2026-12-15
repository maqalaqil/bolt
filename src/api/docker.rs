//! The Docker CLI sends many explicit default values on run and create.
//! Strip only recognized defaults in that envelope, then use the same strict
//! parser as other callers. A non-default field never silently disappears.
use serde_json::Value;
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
        || body["NetworkingConfig"] != defaults()["NetworkingConfig"]
        || body["HostConfig"]["LogConfig"] != defaults()["HostConfig"]["LogConfig"]
    {
        return;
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
    let allowed = defaults();
    host.retain(|key, value| allowed["HostConfig"].get(key) != Some(value));
    body.as_object_mut()
        .unwrap()
        .retain(|key, value| key == "HostConfig" || allowed.get(key) != Some(value));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::parse_create;
    use serde_json::json;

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
            ("NetworkMode", json!("bridge")),
            ("Privileged", json!(true)),
            ("Binds", json!(["/src:/dst:shared"])),
            ("CapAdd", json!(["NET_ADMIN"])),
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
            ("User", json!("nobody")),
            ("Entrypoint", json!("test")),
            ("NetworkingConfig", json!({})),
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

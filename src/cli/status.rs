//! A small projection of Docker inspect. Never send arbitrary JSON, raw
//! server errors or free-form container strings to the desktop client.
use super::{
    args::{Args, Opt},
    list,
};
use crate::client::Client;
use anyhow::{anyhow, ensure, Context, Result};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

pub(super) fn execute(local: &Path, args: Vec<String>) -> Result<i32> {
    let args = Args::parse(
        args,
        "usage: bolt container status [--wsl] ID",
        &[Opt::flag("--wsl", None)],
    )?;
    let id = &args.names(1, 1)?[0];
    let mut client = Client::new(list::endpoint(local, &args), Some(Duration::from_secs(5)));
    let output = snapshot(id, |path| {
        client
            .json("GET", path, None)
            .map_err(|_| anyhow!("could not read the local Bolt API"))
    })?;
    println!("{output}");
    Ok(0)
}

fn snapshot(id: &str, mut get: impl FnMut(&str) -> Result<Value>) -> Result<Value> {
    list::check_id(id)?;
    list::require_bolt(&mut get)?;
    let data = get(&format!("/v1.44/containers/{id}/json"))?;
    ensure!(data["Id"] == id, "container identity changed");
    let state = &data["State"];
    let host = &data["HostConfig"];
    let policy = &host["RestartPolicy"];
    let status = state["Status"].as_str().context("missing state")?;
    ensure!(
        matches!(
            status,
            "running" | "paused" | "restarting" | "created" | "exited"
        ),
        "invalid state"
    );
    let restart = policy["Name"].as_str().context("missing restart policy")?;
    ensure!(
        matches!(restart, "no" | "always" | "unless-stopped" | "on-failure"),
        "invalid restart policy"
    );
    let number = |v: &Value| v.as_u64().context("invalid numeric status field");
    let flag = |v: &Value| v.as_bool().context("invalid boolean status field");
    let (health, failures) = if state["Health"].is_null() {
        ("none", 0)
    } else {
        let check = &state["Health"];
        let health = check["Status"].as_str().context("missing health status")?;
        ensure!(
            matches!(health, "starting" | "healthy" | "unhealthy"),
            "invalid health status"
        );
        (health, number(&check["FailingStreak"])?)
    };
    let exit = match status {
        "exited" | "restarting" => Some(state["ExitCode"].as_i64().context("invalid exit code")?),
        _ => None,
    };
    let pids = match &host["PidsLimit"] {
        Value::Null => 0,
        v => number(v)?,
    };
    // Network and mount names can contain project details. Do not pass
    // those names, a shared container's ID, or any paths to Desktop.
    let network_mode = match host["NetworkMode"].as_str() {
        None | Some("") => None,
        Some(mode @ ("none" | "host" | "bolt-loopback" | "bridge")) => Some(mode),
        Some(mode) if mode.starts_with("container:") => Some("shared"),
        Some(_) => Some("custom"),
    };
    let mount_count = data["Mounts"].as_array().map(Vec::len);
    Ok(json!({
        "id": id, "state": status, "exit_code": exit, "oom_killed": flag(&state["OOMKilled"])?,
        "health":health, "failures": failures, "restarts": number(&data["RestartCount"])?,
        "restart":restart, "max_retries":number(&policy["MaximumRetryCount"])?,
        "auto_remove":flag(&host["AutoRemove"])?, "read_only":flag(&host["ReadonlyRootfs"])?,
        "privileged":flag(&host["Privileged"])?, "memory_bytes":number(&host["Memory"])?,
        "nano_cpus":number(&host["NanoCpus"])?, "cpu_quota":number(&host["CpuQuota"])?,
        "cpu_period":number(&host["CpuPeriod"])?, "pids":pids,
        "network_mode":network_mode, "mount_count":mount_count
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(id: &str) -> Value {
        json!({
            "Id":id, "Args":["private"], "Path":"/private", "Mounts":[{"Source":"/private"}],
            "Config":{"Env":["PASS=private"], "Labels":{"hidden":"private"}, "Cmd":["private"]},
            "State":{"Status":"running", "OOMKilled":false, "ExitCode":0,
                "Health":{"Status":"unhealthy","FailingStreak":2,"Log":[{"Output":"private"}]}},
            "RestartCount":3,
            "HostConfig":{"RestartPolicy":{"Name":"on-failure","MaximumRetryCount":5},
                "AutoRemove":false, "ReadonlyRootfs":false, "Privileged":false,
                "Binds":["/private:/var"], "PidsLimit":null, "Memory":64 << 20,
                "NanoCpus":0,"CpuQuota":12500,"CpuPeriod":50000}
        })
    }

    fn read(data: Value) -> Result<Value> {
        let id = "c".repeat(64);
        snapshot(&id, |route| {
            if route == "/v1.44/version" {
                return Ok(json!({"Platform":{"Name":"Bolt"}, "BoltVersion":"0.3"}));
            }
            assert_eq!(route, format!("/v1.44/containers/{id}/json"));
            Ok(data.clone())
        })
    }

    #[test]
    fn projects_only_known_values_and_hides_running_exit_code() {
        let mut data = fixture(&"c".repeat(64));
        let summary = read(data.clone()).unwrap();
        assert!(!summary.to_string().contains("private"));
        assert_eq!(summary["failures"], 2);
        assert!(summary["exit_code"].is_null());
        assert_eq!(summary["pids"], 0);
        assert_eq!(summary["restarts"], 3);
        data["State"] = json!({"Status":"exited","ExitCode":137,"OOMKilled":true});
        let summary = read(data).unwrap();
        assert_eq!(summary["exit_code"], 137);
        assert_eq!(summary["health"], "none");
        assert_eq!(summary["oom_killed"], true);
    }

    #[test]
    fn network_and_storage_summary_never_echoes_identifiers_or_paths() {
        let mut data = fixture(&"c".repeat(64));
        let summary = read(data.clone()).unwrap();
        assert_eq!(summary["mount_count"], 1);
        assert!(summary["network_mode"].is_null());
        for (mode, expected) in [
            ("none", "none"),
            ("bridge", "bridge"),
            ("host", "host"),
            ("bolt-loopback", "bolt-loopback"),
            ("container:private", "shared"),
            ("private-project", "custom"),
        ] {
            data["HostConfig"]["NetworkMode"] = json!(mode);
            let summary = read(data.clone()).unwrap();
            assert_eq!(summary["network_mode"], expected);
            assert!(!summary.to_string().contains("private"));
        }
        data["Mounts"] = json!([]);
        assert_eq!(read(data.clone()).unwrap()["mount_count"], 0);
        data["Mounts"] = Value::Null;
        assert!(read(data).unwrap()["mount_count"].is_null());
    }

    #[test]
    fn rejects_different_identity_bad_fields_and_untrusted_strings() {
        assert!(snapshot("name", |_| panic!("invalid ID requested")).is_err());
        assert!(read(fixture(&"d".repeat(64))).is_err());
        for path in [
            "/State/Health/Status",
            "/HostConfig/Memory",
            "/HostConfig/Privileged",
            "/HostConfig/RestartPolicy/Name",
        ] {
            let mut value = fixture(&"c".repeat(64));
            *value.pointer_mut(path).unwrap() = json!("private");
            let error = read(value).unwrap_err();
            assert!(!error.to_string().contains("private"));
        }
    }
}

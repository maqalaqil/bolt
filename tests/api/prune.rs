//! Pruning only drops exited records on a private Bolt socket.
use super::{docker, docker_command, events::until, read_reply, Server};
use serde_json::{json, Value};
use std::time::Duration;

const ROUTE: &str = "/v1.44/containers/prune";

#[test]
fn reject_invalid_prune_requests_and_return_an_empty_report() {
    let mut server = Server::start("prune-invalid");
    let body = r#"{"filters":"{}"}"#;
    read_reply(server.request("POST", ROUTE, body), 400);
    for query in [
        "force=1",
        "filters=%zz",
        "filters={}&filters={}",
        "filters=[]",
        "filters=null",
        r#"filters={"unknown":["x"]}"#,
        r#"filters={"label":[]}"#,
        r#"filters={"label":["ok"],"label":["no"]}"#,
        r#"filters={"label!":{"keep":false}}"#,
        r#"filters={"label!":["=bad"]}"#,
        r#"filters={"until":["1","2"]}"#,
        r#"filters={"until":["18446744073709551615h"]}"#,
        r#"filters={"until":["-1"]}"#,
        r#"filters={"until":["s"]}"#,
        r#"filters={"until":["1d"]}"#,
    ] {
        server.call("POST", &format!("{ROUTE}?{query}"), 400);
    }
    for route in [ROUTE, "/containers/prune?filters=%7B%7D"] {
        assert_eq!(
            server.call("POST", route, 200),
            json!({"ContainersDeleted":[],"SpaceReclaimed":0})
        );
    }
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn only_completed_records_are_pruned_and_removed_waiters_keep_exit_codes() {
    let mut server = Server::with_demo("prune-records");
    let created = server.create(&["true"], json!({"NetworkMode":"none"}));
    let live = server.launch(&["sleep", "30"]);
    let completed = |labels: Value| {
        let path = server.create_body(&json!({
            "Image":"demo","Cmd":["sh","-c","exit 17"],"Labels":labels,
            "HostConfig":{"NetworkMode":"none"}
        }));
        server.call("POST", &format!("{path}/start"), 204);
        assert_eq!(
            server.call("POST", &format!("{path}/wait"), 200)["StatusCode"],
            17
        );
        path
    };
    let job = completed(json!({"team":"a+b","test":"","keep":"no"}));
    let protected = completed(json!({"team":"a+b","test":"","keep":"yes"}));
    let other = completed(json!({"team":"a+b"}));
    let removed = server.subscribe(&job, "removed");
    let id = job.rsplit('/').next().unwrap();
    let prune =
        |filters: &str, code| server.call("POST", &format!("{ROUTE}?filters={filters}"), code);
    prune(r#"{"label":["team"],"until":["bad"]}"#, 400);
    for age in ["1h", "5m", "3600s", "1"] {
        assert_eq!(
            prune(&json!({"until":[age]}).to_string(), 200)["ContainersDeleted"],
            json!([])
        );
    }
    assert_eq!(
        prune(
            r#"{"label":["team=a%2Bb","test="],"label!":{"keep=yes":true},"until":["0s"]}"#,
            200
        ),
        json!({"ContainersDeleted":[id],"SpaceReclaimed":0})
    );
    let exit: Value = serde_json::from_reader(removed).unwrap();
    assert_eq!(exit["StatusCode"], 17);
    server.call("GET", &format!("{job}/json"), 404);
    for path in [&protected, &other] {
        server.call("GET", &format!("{path}/json"), 200);
    }
    let remaining = server.call("POST", ROUTE, 200);
    assert_eq!(remaining["ContainersDeleted"].as_array().unwrap().len(), 2);
    assert_eq!(
        server.call("POST", ROUTE, 200)["ContainersDeleted"],
        json!([])
    );
    for (path, state) in [(created, "created"), (live, "running")] {
        assert_eq!(
            server.call("GET", &format!("{path}/json"), 200)["State"]["Status"],
            state
        );
        server.call("DELETE", &format!("{path}?force=1"), 204);
    }
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS, mount_setattr and Linux user namespaces"]
fn docker_prune_releases_volume_leases_and_emits_one_destroy_event() {
    let mut server = Server::with_demo("prune-cli");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let job = server.create_body(&json!({
        "Image":"demo", "Cmd":["true"],"Labels":{"team":"demo"},
        "HostConfig":{"NetworkMode":"none","Binds":["prune-cache:/cache"]}
    }));
    let id = job.rsplit('/').next().unwrap();
    server.call("POST", &format!("{job}/start"), 204);
    assert_eq!(
        server.call("POST", &format!("{job}/wait"), 200)["StatusCode"],
        0
    );
    server.call("DELETE", "/volumes/prune-cache", 409);
    let output = docker(
        &server,
        &[
            "container",
            "prune",
            "--force",
            "--filter",
            "label=team=demo",
            "--filter",
            "label!=keep",
        ],
    );
    assert!(output.contains(id), "{output}");
    server.call("GET", "/volumes/prune-cache", 200);
    server.call("DELETE", "/volumes/prune-cache", 204);
    let events = docker(
        &server,
        &[
            "events",
            "--since",
            "1h",
            "--until",
            &until(Duration::ZERO),
            "--filter",
            "event=destroy",
            "--filter",
            "type=container",
            "--format",
            "{{.Actor.ID}}",
        ],
    );
    assert_eq!(events.trim(), id);
    server.shutdown();
}

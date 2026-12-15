//! Built-in network discovery via Bolt's private compatibility socket.
use super::{docker, docker_command, read_reply, Server};
use serde_json::{json, Value};

#[test]
fn network_discovery_is_bounded_and_never_exposes_host_networks() {
    let mut server = Server::start("networks");
    let rows = server.call("GET", "/v1.44/networks", 200);
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[0]["Name"], "none");
    assert_eq!(rows[0]["Driver"], "null");
    assert_eq!(rows[1]["Name"], "bolt-loopback");
    assert_ne!(rows[0]["Id"], rows[1]["Id"]);
    let id = rows[1]["Id"].as_str().unwrap();
    assert_eq!(id.len(), 64);
    for key in ["bolt-loopback", id, &id[..12]] {
        let target = format!("/networks/{key}?scope=local&verbose=true");
        let inspected = server.call("GET", &target, 200);
        assert_eq!(inspected, rows[1]);
        assert_eq!(inspected["Containers"], json!({}));
        assert_eq!(inspected["Internal"], true);
    }

    let list = |f: Value| server.call("GET", &format!("/networks?filters={f}"), 200);
    for filter in [
        json!({"driver":["bolt-loopback"],"scope":["local"]}),
        json!({"name":{"^bolt":true},"type":["builtin"]}),
        json!({"name":["unknown","back$"]}),
        json!({"name":["loop"]}),
        json!({"id":[&id[..12]]}),
    ] {
        assert_eq!(list(filter), json!([rows[1]]));
    }
    for filter in [
        json!({"type":["custom"]}),
        json!({"scope":["swarm"]}),
        json!({"name":{"example_default":true}}),
        json!({"name":["^loopback$"]}),
        json!({"driver":["null"],"name":["loop"]}),
        json!({"label":{"com.docker.compose.project=example":true}}),
    ] {
        assert_eq!(list(filter), json!([]));
    }
    for path in [
        "/networks?filters=[]",
        "/networks?filters=%XX",
        "/networks?filters={}&filters={}",
        "/networks?other=true",
        "/networks/none?verbose=bad",
        "/networks/none?scope=local&scope=local",
        "/networks/none/extra",
    ] {
        server.call("GET", path, 400);
    }
    for filter in [
        json!({"name":[".*"]}),
        json!({"name":[]}),
        json!({"type":["anything"]}),
        json!({"label":{"disabled":false}}),
        json!({"driver":[""]}),
        json!({"id":["not-hex"]}),
        json!({"unexpected":["host"]}),
    ] {
        server.call("GET", &format!("/networks?filters={filter}"), 400);
    }
    read_reply(server.request("GET", "/networks", "{}"), 400);
    let denied = read_reply(
        server.request(
            "POST",
            "/v1.44/networks/create",
            r#"{"Name":"lab_default"}"#,
        ),
        400,
    );
    assert!(denied["message"].as_str().unwrap().contains("network_mode"));
    server.call("GET", "/networks/lab_default", 404);
    server.call("GET", "/networks/host", 404);
    server.call("GET", "/networks/none?scope=swarm", 404);
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, Linux namespaces and BOLT_TEST_ROOTFS"]
fn docker_networks_track_live_jobs_across_rename_and_exit() {
    let mut server = Server::with_demo("network-cli");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let names = docker(
        &server,
        &[
            "network",
            "list",
            "--format",
            "{{.Name}}",
            "--filter",
            "type=builtin",
        ],
    );
    let mut names = names.lines().collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(names, ["bolt-loopback", "none"]);
    assert!(docker(
        &server,
        &[
            "network",
            "ls",
            "-q",
            "--filter",
            "label=com.docker.compose.project=example",
        ],
    )
    .is_empty());
    let short = docker(
        &server,
        &["network", "ls", "-q", "--filter", "name=loopback"],
    );
    let key = short.trim();
    assert_eq!(key.len(), 12);
    let inspect = || {
        let text = docker(&server, &["network", "inspect", "--verbose", key]);
        serde_json::from_str::<Value>(&text).unwrap()[0].clone()
    };
    let path = server.create(&["sleep", "60"], json!({"NetworkMode":"bolt-loopback"}));
    let id = path.strip_prefix("/containers/").unwrap();
    assert_eq!(inspect()["Containers"], json!({}));
    server.call("POST", &format!("{path}/start"), 204);
    let offline = server.launch(&["sleep", "60"]);
    let net = inspect();
    assert_eq!(net["Name"], "bolt-loopback");
    let members = &net["Containers"];
    assert_eq!(members.as_object().unwrap().len(), 1);
    assert_eq!(members[id]["Name"], format!("bolt-{}", &id[..12]));
    assert_eq!(members[id]["IPv4Address"], "");
    let by_name = docker(&server, &["network", "inspect", "bolt-loopback"]);
    assert_eq!(serde_json::from_str::<Value>(&by_name).unwrap()[0], net);
    for filter in [key, "bolt-loopback"] {
        let cid = docker(
            &server,
            &[
                "ps",
                "-q",
                "--no-trunc",
                "--filter",
                &format!("network={filter}"),
            ],
        );
        assert_eq!(cid.trim(), id);
    }
    let container = server.call("GET", &format!("{path}/json"), 200);
    let endpoint = &container["NetworkSettings"]["Networks"]["bolt-loopback"];
    assert_eq!(endpoint["NetworkID"], net["Id"]);
    assert_eq!(endpoint["EndpointID"], members[id]["EndpointID"]);
    assert_eq!(endpoint["EndpointID"].as_str().unwrap().len(), 64);
    docker(&server, &["rename", id, "renamed"]);
    assert_eq!(inspect()["Containers"][id]["Name"], "renamed");
    docker(&server, &["kill", id]);
    server.call("POST", &format!("{path}/wait"), 200);
    assert_eq!(inspect()["Containers"], json!({}));
    let denied = server.call("POST", &format!("{path}/start"), 409);
    assert!(denied["message"].as_str().unwrap().contains("Recreate"));
    let exited = server.call("GET", &format!("{path}/json"), 200);
    assert_eq!(
        exited["NetworkSettings"]["Networks"]["bolt-loopback"]["EndpointID"],
        ""
    );
    let none = server.call("GET", "/networks/none", 200);
    assert!(none["Containers"]
        .get(offline.strip_prefix("/containers/").unwrap())
        .is_some());
    server.shutdown();
}

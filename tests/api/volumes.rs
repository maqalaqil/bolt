//! Exercise the shared Bolt and Docker volume store through real Unix sockets.
use super::{docker, docker_command, read_reply, Server};
use serde_json::{json, Value};
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    process::{Command, Stdio},
};

fn create(server: &Server, body: Value, status: u16) -> Value {
    read_reply(
        server.request("POST", "/v1.44/volumes/create", &body.to_string()),
        status,
    )
}

fn names(server: &Server, filters: Value) -> Vec<String> {
    let path = format!("/v1.44/volumes?filters={filters}");
    server.call("GET", &path, 200)["Volumes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["Name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn volume_api_shares_cli_store_and_never_removes_data() {
    let mut server = Server::start("volume-api");
    assert!(names(&server, json!({})).is_empty());
    let name = "my-cache.1";
    let path = server.base.join("volumes").join(name);
    let url = format!("/volumes/{name}");
    let info = create(
        &server,
        json!({"Name":name,"Driver":"local","DriverOpts":{},"Labels":null}),
        201,
    );
    assert_eq!(info["Driver"], "local");
    assert_eq!(info["Scope"], "local");
    assert_eq!(
        info["Mountpoint"],
        path.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(create(&server, json!({"Name":name}), 201), info);
    assert_eq!(server.call("GET", &url, 200), info);
    let output = Command::new(env!("CARGO_BIN_EXE_bolt"))
        .env("BOLT_HOME", &server.base)
        .args(["volume", "inspect", name])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([info])
    );
    let anonymous = create(&server, json!({}), 201);
    let generated = anonymous["Name"].as_str().unwrap();
    assert!(generated.len() == 64 && generated.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        names(
            &server,
            json!({"name":{"^my-cache":true},"driver":["local"]})
        ),
        [name]
    );
    assert!(names(&server, json!({"driver":["remote"]})).is_empty());
    assert_eq!(names(&server, json!({"dangling":["true"]})).len(), 2);
    assert!(names(&server, json!({"dangling":["false"]})).is_empty());
    assert_eq!(
        server.call(
            "GET",
            "/volumes?filters=%7B%22name%22%3A%5B%22%5Emy-cache%22%5D%7D",
            200
        )["Volumes"],
        json!([info])
    );
    server.call("DELETE", &format!("/volumes/{generated}"), 204);
    fs::write(path.join("sentinel"), b"keep me").unwrap();
    for suffix in ["", "?force=1", "?force=true"] {
        server.call("DELETE", &format!("{url}{suffix}"), 409);
        assert_eq!(fs::read(path.join("sentinel")).unwrap(), b"keep me");
    }
    fs::remove_file(path.join("sentinel")).unwrap();
    server.call("DELETE", &url, 204);
    server.call("GET", &url, 404);
    server.call("DELETE", &url, 404);
    server.call("DELETE", &format!("{url}?force=1"), 204);
    assert!(names(&server, json!({})).is_empty());
    server.shutdown();
}

#[test]
fn volume_validation_fails_closed_before_mutation() {
    let mut server = Server::start("vol-validate");
    for options in [
        json!([]),
        json!({"Name":null}),
        json!({"Name":".."}),
        json!({"Name":"bad/name"}),
        json!({"Name":"bad","Driver":"external"}),
        json!({"Name":"bad","DriverOpts":{"device":"/etc"}}),
        json!({"Name":"bad","Labels":{"project":"lab"}}),
        json!({"Name":"bad","Other":false}),
    ] {
        create(&server, options, 400);
    }
    for path in [
        "/volumes/..",
        "/volumes/a/b",
        "/volumes/%2e%2e",
        "/volumes?unknown=1",
        "/volumes?filters=%ZZ",
        "/volumes?filters=[]",
        r#"/volumes?filters={"dangling":["invalid"]}"#,
        r#"/volumes?filters={"name":{"bad":false}}"#,
        r#"/volumes?filters={"label":["env"]}"#,
    ] {
        server.call("GET", path, 400);
    }
    assert!(names(&server, json!({})).is_empty());
    let root = server.base.join("volumes");
    let safe = server.base.join("outside");
    fs::create_dir(&safe).unwrap();
    symlink(&safe, &root).unwrap();
    create(&server, json!({"Name":"bad"}), 409);
    assert!(!safe.join("bad").exists());
    fs::remove_file(&root).unwrap();
    fs::create_dir(&root).unwrap();
    symlink(&safe, root.join("bad")).unwrap();
    create(&server, json!({"Name":"bad"}), 409);
    server.call("GET", "/volumes/bad", 409);
    server.call("DELETE", "/volumes/bad?force=1", 409);
    server.call("GET", "/volumes", 500);
    assert!(safe.is_dir());
    assert!(root.join("bad").is_symlink());
    server.shutdown();
}

#[test]
#[ignore = "requires Linux rootless namespaces, mount_setattr and BOLT_TEST_ROOTFS"]
fn volume_references_survive_exit_and_block_both_removal_interfaces() {
    let mut server = Server::with_demo("volume-busy");
    let owner = server.create(
        &["true"],
        json!({"NetworkMode":"none","Binds":["shared:/one","shared:/two:ro"]}),
    );
    for stage in ["created", "exited"] {
        if stage == "exited" {
            server.call("POST", &format!("{owner}/start"), 204);
            assert_eq!(
                server.call("POST", &format!("{owner}/wait"), 200)["StatusCode"],
                0
            );
        }
        assert_eq!(names(&server, json!({"dangling":["false"]})), ["shared"]);
        assert!(names(&server, json!({"dangling":["true"]})).is_empty());
        server.call("DELETE", "/volumes/shared?force=1", 409);
        let status = Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", &server.base)
            .args(["volume", "rm", "shared"])
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(125));
    }
    server.call("DELETE", &owner, 204);
    assert_eq!(names(&server, json!({"dangling":["true"]})), ["shared"]);
    server.call("DELETE", "/volumes/shared", 204);
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI"]
fn docker_volume_lifecycle_and_filters() {
    let mut server = Server::start("vol-docker");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let call = |args: &[&str]| {
        let mut cmd = vec!["volume"];
        cmd.extend_from_slice(args);
        docker(&server, &cmd).trim().to_owned()
    };
    assert_eq!(
        call(&["create", "--driver", "local", "dev.cache"]),
        "dev.cache"
    );
    assert_eq!(call(&["create", "dev.cache"]), "dev.cache");
    assert_eq!(
        call(&[
            "ls",
            "-q",
            "--filter",
            "name=dev.cache",
            "--filter",
            "driver=local"
        ]),
        "dev.cache"
    );
    assert_eq!(call(&["ls", "-q", "-f", "dangling=true"]), "dev.cache");
    let inspected: Value = serde_json::from_str(&call(&["inspect", "dev.cache"])).unwrap();
    assert_eq!(inspected[0]["Name"], "dev.cache");
    assert_eq!(inspected[0]["Driver"], "local");
    assert_eq!(call(&["rm", "dev.cache"]), "dev.cache");
    assert!(call(&["ls", "-q"]).is_empty());
    let generated = call(&["create"]);
    assert_eq!(generated.len(), 64);
    assert_eq!(call(&["rm", "-f", &generated]), generated);
    server.shutdown();
}

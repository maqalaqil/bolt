//! Exercise the shared Bolt and Docker volume store through real Unix sockets.
use super::{docker, docker_command, read_reply, Server};
use serde_json::{json, Value};
use std::{
    fs,
    io::Read,
    os::fd::AsRawFd,
    os::unix::fs::{symlink, PermissionsExt},
    os::unix::net::UnixStream,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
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

/// Files of removed volumes are deleted without delaying other requests.
fn trash_becomes_empty(server: &Server) {
    let trash = server.base.join("volume-trash");
    let deadline = Instant::now() + Duration::from_secs(10);
    while fs::read_dir(&trash).unwrap().count() != 0 {
        assert!(Instant::now() < deadline, "removed files remain");
        std::thread::sleep(Duration::from_millis(10));
    }
}

const PRUNE_ALL: &str = r#"/v1.44/volumes/prune?filters={"all":{"true":true}}"#;

#[test]
fn volume_prune_validates_every_filter_before_removing_anything() {
    let mut server = Server::start("vol-prune");
    for (name, labels) in [
        ("empty", json!({"project":"ci","cache":""})),
        ("kept", json!({"project":"ci","cache":"","keep":"yes"})),
        ("data", json!({"project":"ci","cache":""})),
        ("other", json!({"project":"ci"})),
    ] {
        create(&server, json!({"Name":name,"Labels":labels}), 201);
    }
    let generated = create(&server, json!({}), 201);
    let file = server.base.join("volumes/data/keep");
    fs::write(&file, b"important").unwrap();
    fs::hard_link(&file, file.with_file_name("same")).unwrap();
    let before = names(&server, json!({}));
    read_reply(server.request("POST", PRUNE_ALL, "{}"), 400);
    for query in [
        "all=1",
        "filters=%xx",
        "filters=[]",
        r#"filters={"all":["1"]}&filters={}"#,
        r#"filters={"all":["1"]}&force=1"#,
        r#"filters={"all":["true"],"all":["true"]}"#,
        r#"filters={"all":["1","0"]}"#,
        r#"filters={"all":["yes"]}"#,
        r#"filters={"all":{"true":false}}"#,
        r#"filters={"all":["1"],"name":["empty"]}"#,
        r#"filters={"all":["1"],"label":[]}"#,
        r#"filters={"all":["1"],"label!":{"keep":false}}"#,
        r#"filters={"all":["1"],"label":["project"],"label":["cache"]}"#,
    ] {
        server.call("POST", &format!("/volumes/prune?{query}"), 400);
    }
    // Without `all`, only the volume that nobody named is selected.
    for (path, selected) in [
        (r#"/volumes/prune?filters={"label":["project"]}"#, json!([])),
        (
            r#"/volumes/prune?filters={"all":["false"]}"#,
            json!([generated["Name"]]),
        ),
        ("/volumes/prune", json!([])),
    ] {
        assert_eq!(
            server.call("POST", path, 200),
            json!({"VolumesDeleted":selected,"SpaceReclaimed":0})
        );
    }
    assert_eq!(names(&server, json!({})).len(), before.len() - 1);
    let filtered = r#"/volumes/prune?filters={"all":["1"],"label":["project=ci","cache="],"label!":{"keep=yes":true}}"#;
    assert_eq!(
        server.call("POST", filtered, 200),
        json!({"VolumesDeleted":["data","empty"],"SpaceReclaimed":9})
    );
    assert!(!server.base.join("volume-labels/empty").exists());
    assert_eq!(names(&server, json!({"label":["keep"]})), ["kept"]);
    server.call("GET", "/volumes/other", 200);
    let deleted = server.call("POST", PRUNE_ALL, 200);
    let removed = deleted["VolumesDeleted"].as_array().unwrap();
    assert_eq!(removed, &["kept", "other"]);
    assert!(names(&server, json!({})).is_empty());
    assert_eq!(
        server.call("POST", PRUNE_ALL, 200)["VolumesDeleted"],
        json!([])
    );
    server.shutdown();
}

#[test]
fn volume_api_shares_cli_store_and_removes_data_with_its_volume() {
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
    let mode = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o755);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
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
    // Data goes with the volume. Its name is free as soon as the call returns.
    fs::create_dir(path.join("folder")).unwrap();
    fs::write(path.join("folder/data"), b"old").unwrap();
    server.call("DELETE", &url, 204);
    server.call("GET", &url, 404);
    create(&server, json!({"Name":name}), 201);
    assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
    trash_becomes_empty(&server);
    server.call("DELETE", &url, 204);
    server.call("GET", &url, 404);
    server.call("DELETE", &url, 404);
    server.call("DELETE", &format!("{url}?force=1"), 204);
    assert!(names(&server, json!({})).is_empty());
    server.shutdown();
}

#[test]
fn java_null_driver_uses_the_local_volume_driver() {
    let mut server = Server::start("volume-java");
    let info = create(
        &server,
        json!({"Name":"node-data","Driver":null,"DriverOpts":null,
        "Labels":{"service":"node"}}),
        201,
    );
    assert_eq!(info["Driver"], "local");
    assert_eq!(info["Labels"]["service"], "node");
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
        json!({"Name":"bad","Labels":{"project":true}}),
        json!({"Name":"bad","Labels":{"k=v":"lab"}}),
        json!({"Name":"bad","Labels":{"k":"x".repeat(8192)}}),
        json!({"Name":"bad","Labels":{"k":"\0"}}),
        json!({"Name":"bad","Other":false}),
    ] {
        create(&server, options, 400);
    }
    for body in [
        r#"{"Name":"bad","Labels":null,"Labels":{}}"#,
        r#"{"Name":"bad","Labels":{"a":"first","a":"second"}}"#,
    ] {
        read_reply(server.request("POST", "/volumes/create", body), 400);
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
        r#"/volumes?filters={"label":["=bad"]}"#,
        r#"/volumes?filters={"label":[]}"#,
        r#"/volumes?filters={"label":{"env":false}}"#,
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
    server.call("POST", PRUNE_ALL, 500);
    assert!(safe.is_dir());
    assert!(root.join("bad").is_symlink());
    server.shutdown();
}

#[test]
#[ignore = "requires Linux rootless namespaces, mount_setattr and BOLT_TEST_ROOTFS"]
fn volume_references_survive_exit_and_block_both_removal_interfaces() {
    let mut server = Server::with_demo("volume-busy");
    let owner = server.create(
        &["sleep", "60"],
        json!({"NetworkMode":"none","Binds":["shared:/one","shared:/two:ro"]}),
    );
    for stage in ["created", "running", "exited"] {
        if stage == "running" {
            server.call("POST", &format!("{owner}/start"), 204);
        } else if stage == "exited" {
            server.call("POST", &format!("{owner}/kill"), 204);
            server.call("POST", &format!("{owner}/wait"), 200);
        }
        assert_eq!(
            server.call("POST", PRUNE_ALL, 200)["VolumesDeleted"],
            json!([])
        );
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
    assert_eq!(
        server.call("POST", PRUNE_ALL, 200)["VolumesDeleted"],
        json!(["shared"])
    );
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI"]
fn docker_volume_prune_respects_labels_and_emits_destroy_once() {
    let mut server = Server::start("vol-prune-cli");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    for (name, purpose) in [("build", "cache"), ("protected", "keep")] {
        docker(
            &server,
            &[
                "volume",
                "create",
                "--label",
                "project=demo",
                "--label",
                purpose,
                name,
            ],
        );
    }
    docker(&server, &["volume", "create", "other"]);
    docker(&server, &["volume", "prune", "--force"]);
    assert_eq!(names(&server, json!({})), ["build", "other", "protected"]);
    let report = docker(
        &server,
        &[
            "volume",
            "prune",
            "--all",
            "--force",
            "--filter",
            "label=project=demo",
            "--filter",
            "label!=keep",
        ],
    );
    assert!(report.lines().any(|line| line == "build"), "{report}");
    assert_eq!(names(&server, json!({})), ["other", "protected"]);
    let events = docker(
        &server,
        &[
            "events",
            "--since",
            "1h",
            "--until",
            &super::events::until(std::time::Duration::ZERO),
            "--filter",
            "event=destroy",
            "--filter",
            "type=volume",
            "--format",
            "{{.Actor.ID}}",
        ],
    );
    assert_eq!(events.trim(), "build");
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
        call(&[
            "create",
            "--driver",
            "local",
            "--label",
            "project=example",
            "--label",
            "flag=",
            "dev.cache"
        ]),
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
    assert_eq!(
        call(&[
            "ls",
            "-q",
            "-f",
            "label=project=example",
            "-f",
            "label=flag"
        ]),
        "dev.cache"
    );
    assert!(call(&["ls", "-q", "-f", "label=project=other"]).is_empty());
    let labels = call(&["ls", "--format", "{{.Labels}}"]);
    let mut labels = labels.split(',').collect::<Vec<_>>();
    labels.sort_unstable();
    assert_eq!(labels, ["flag=", "project=example"]);
    let inspected: Value = serde_json::from_str(&call(&["inspect", "dev.cache"])).unwrap();
    assert_eq!(
        inspected[0]["Labels"],
        json!({"project":"example", "flag":""})
    );
    assert_eq!(inspected[0]["Name"], "dev.cache");
    assert_eq!(inspected[0]["Driver"], "local");
    assert_eq!(call(&["rm", "dev.cache"]), "dev.cache");
    assert!(call(&["ls", "-q"]).is_empty());
    let generated = call(&["create"]);
    assert_eq!(generated.len(), 64);
    assert_eq!(call(&["rm", "-f", &generated]), generated);
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS, mount_setattr and Linux user namespaces"]
fn docker_volume_roundtrips_through_external_compose_service() {
    if std::env::var_os("BOLT_TEST_DOCKER_CLI").is_none()
        || std::env::var_os("BOLT_TEST_ROOTFS").is_none()
    {
        return;
    }
    let mut server = Server::with_demo("vol-compose");
    let run = |volume: &str, script: &str| {
        docker(
            &server,
            &[
                "run",
                "--rm",
                "--network=none",
                "--pull=never",
                "-v",
                volume,
                "demo",
                "sh",
                "-ec",
                script,
            ],
        )
    };
    docker(
        &server,
        &["volume", "create", "--label=owner=ci", "shared-data"],
    );
    run("shared-data:/data", "echo docker > /data/value");
    fs::write(
        server.base.join("compose.yaml"),
        r#"
volumes:
  cache: {external: true, name: shared-data}
services:
  writer:
    image: demo
    volumes: ["cache:/cache"]
    command: [sh, -ec, 'grep -qx docker /cache/value; echo composed >> /cache/value; exec sleep 30']
    healthcheck:
      test: [CMD, grep, -qx, composed, /cache/value]
      interval: 50ms
      timeout: 2s
      retries: 5
"#,
    )
    .unwrap();
    let compose = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", &server.base)
            .current_dir(&server.base)
            .arg("compose")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    // Wait for the write to be visible before tearing down the service.
    compose(&["up", "--wait-timeout", "10"]);
    compose(&["down", "-t", "0"]);
    assert_eq!(
        server.call("GET", "/volumes/shared-data", 200)["Labels"],
        json!({"owner":"ci"})
    );
    assert_eq!(
        run("shared-data:/data:ro", "cat /data/value"),
        "docker\ncomposed\n"
    );
    server.shutdown();
}

#[test]
fn volume_labels_survive_restart_and_follow_the_volume_lifetime() {
    use super::{thread, Duration, Instant, UnixStream, TIMEOUT};
    let mut server = Server::start("vol-labels");
    let data = server.base.join("volumes/cache");
    let metadata = server.base.join("volume-labels/cache");
    let labels = json!({"project":"lab","flag":"","url":"x=a+b&y=2"});
    let info = create(&server, json!({"Name":"cache","Labels":labels}), 201);
    assert_eq!(info["Labels"], labels);
    assert_eq!(
        metadata.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(fs::read_dir(&data).unwrap().next().is_none());
    assert_eq!(
        create(
            &server,
            json!({"Name":"cache","Labels":{"project":"other"}}),
            201
        ),
        info
    );
    create(
        &server,
        json!({"Name":"other","Labels":{"project":"lab"}}),
        201,
    );
    assert_eq!(
        names(&server, json!({"label":["project"]})),
        ["cache", "other"]
    );
    assert_eq!(
        names(
            &server,
            json!({"label":{"project=lab":true,"flag=":true},"dangling":["true"]})
        ),
        ["cache"]
    );
    assert_eq!(
        names(&server, json!({"label":["url=x=a%2Bb%26y=2"]})),
        ["cache"]
    );
    assert!(names(&server, json!({"label":["project=other","flag"]})).is_empty());
    assert!(names(&server, json!({"label":["flag=x"]})).is_empty());

    server.shutdown();
    let output = Command::new(env!("CARGO_BIN_EXE_bolt"))
        .env("BOLT_HOME", &server.base)
        .args(["volume", "inspect", "cache"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([info])
    );
    let socket = server.base.join("api.sock");
    server.process = Command::new(env!("CARGO_BIN_EXE_bolt"))
        .env("BOLT_HOME", &server.base)
        .env_remove("BOLT_CGROUP_PARENT")
        .args(["serve", "--socket"])
        .arg(&socket)
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + TIMEOUT;
    while UnixStream::connect(&socket).is_err() {
        assert!(server.process.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(server.call("GET", "/volumes/cache", 200), info);
    fs::write(data.join("keep"), b"data").unwrap();
    // A refused removal keeps the labels with the data.
    let lease = fs::File::open(&data).unwrap();
    // SAFETY: a live descriptor and integer flags.
    assert_eq!(unsafe { libc::flock(lease.as_raw_fd(), libc::LOCK_SH) }, 0);
    server.call("DELETE", "/volumes/cache?force=1", 409);
    assert_eq!(server.call("GET", "/volumes/cache", 200), info);
    assert_eq!(fs::read(data.join("keep")).unwrap(), b"data");
    // A test that starts a program at this moment still has a copy.
    let inherited = lease.try_clone().unwrap();
    super::release_lock(lease);
    server.call("DELETE", "/volumes/cache", 204);
    drop(inherited);
    assert!(!metadata.exists());
    // Simulate a daemon interrupted between rmdir and metadata cleanup.
    fs::write(&metadata, labels.to_string()).unwrap();
    assert_eq!(
        create(&server, json!({"Name":"cache"}), 201)["Labels"],
        json!({})
    );
    assert!(!metadata.exists());
    assert!(Command::new(env!("CARGO_BIN_EXE_bolt"))
        .env("BOLT_HOME", &server.base)
        .args(["volume", "rm", "other"])
        .status()
        .unwrap()
        .success());
    assert!(!server.base.join("volume-labels/other").exists());
    server.shutdown();
}

#[test]
fn volume_label_files_are_never_followed_or_mounted() {
    let mut server = Server::start("vol-label-path");
    let outside = server.base.join("outside");
    fs::create_dir(&outside).unwrap();
    let dir = server.base.join("volume-labels");
    symlink(&outside, &dir).unwrap();
    let options = json!({"Name":"cache","Labels":{"project":"lab"}});
    create(&server, options.clone(), 409);
    assert!(!server.base.join("volumes/cache").exists());
    assert!(!outside.join("cache").exists());
    fs::remove_file(&dir).unwrap();
    create(&server, options, 201);
    let file = dir.join("cache");
    fs::rename(&file, outside.join("cache")).unwrap();
    symlink(outside.join("cache"), &file).unwrap();
    server.call("GET", "/volumes/cache", 500);
    server.call("GET", "/volumes", 500);
    server.call("DELETE", "/volumes/cache", 500);
    server.call("POST", PRUNE_ALL, 500);
    assert!(server.base.join("volumes/cache").is_dir());
    fs::remove_file(&file).unwrap();
    fs::write(&file, b"broken").unwrap();
    server.call("GET", "/volumes/cache", 500);
    server.shutdown();
}

#[test]
fn duplicate_stored_labels_cannot_bypass_prune_protection() {
    let mut server = Server::start("vol-label-dupe");
    let info = create(
        &server,
        json!({"Name":"cache","Labels":{"keep":"yes"}}),
        201,
    );
    let file = server.base.join("volume-labels/cache");
    let original = fs::read(&file).unwrap();
    let prune = r#"/volumes/prune?filters={"all":["true"],"label!":["keep=yes"]}"#;
    for invalid in [
        r#"{"keep":"yes","keep":"no"}"#,
        r#"{"keep":"yes","\u006beep":"no"}"#,
    ] {
        fs::write(&file, invalid).unwrap();
        server.call("GET", "/volumes/cache", 500);
        server.call("DELETE", "/volumes/cache?force=1", 500);
        server.call("POST", prune, 500);
        assert!(server.base.join("volumes/cache").is_dir());
        assert_eq!(fs::read_to_string(&file).unwrap(), invalid);
    }
    fs::write(file, original).unwrap();
    assert_eq!(server.call("POST", prune, 200)["VolumesDeleted"], json!([]));
    assert_eq!(server.call("GET", "/volumes/cache", 200), info);
    server.shutdown();
}

#[test]
fn concurrent_volume_changes_do_not_replace_labels() {
    use std::os::fd::AsRawFd;
    let mut server = Server::start("vol-label-lock");
    let info = create(
        &server,
        json!({"Name":"cache","Labels":{"project":"lab"}}),
        201,
    );
    let root = server.base.join("volumes");
    let guard = fs::File::open(&root).unwrap();
    // SAFETY: the directory descriptor remains open through the requests.
    assert_eq!(
        unsafe { libc::flock(guard.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    create(
        &server,
        json!({"Name":"other","Labels":{"project":"new"}}),
        409,
    );
    assert!(!root.join("other").exists());
    assert!(!server.base.join("volume-labels/other").exists());
    server.call("DELETE", "/volumes/cache", 409);
    // A suspended writer should not block reads or reuse of published names.
    assert_eq!(create(&server, json!({"Name":"cache"}), 201), info);
    super::release_lock(guard);
    let lease = fs::File::open(root.join("cache")).unwrap();
    // SAFETY: this holds the same kind of shared lease as a container.
    assert_eq!(
        unsafe { libc::flock(lease.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) },
        0
    );
    server.call("DELETE", "/volumes/cache?force=true", 409);
    assert_eq!(
        server.call("POST", PRUNE_ALL, 200)["VolumesDeleted"],
        json!([])
    );
    assert_eq!(server.call("GET", "/volumes/cache", 200), info);
    // Model a sibling test between fork and exec deterministically.
    let inherited = lease.try_clone().unwrap();
    super::release_lock(lease);
    server.call("DELETE", "/volumes/cache", 204);
    assert!(!server.base.join("volume-labels/cache").exists());
    drop(inherited);
    server.shutdown();
}

#[test]
fn volume_response_budget_applies_only_to_matching_rows() {
    let mut server = Server::start("volume-budget");
    create(
        &server,
        json!({"Name":"single","Labels":{"small":"yes"}}),
        201,
    );
    let data = serde_json::to_vec(&json!({"padding": "x".repeat(8100)})).unwrap();
    for i in 0..130 {
        let name = format!("large-{i}");
        fs::create_dir(server.base.join("volumes").join(&name)).unwrap();
        fs::write(server.base.join("volume-labels").join(&name), &data).unwrap();
    }
    let response = server.call("GET", "/volumes", 500);
    assert!(response["message"].as_str().unwrap().contains("1 MiB"));
    assert!(response.get("Volumes").is_none());
    assert_eq!(names(&server, json!({"label":["small=yes"]})), ["single"]);
    server.shutdown();
}

#[test]
fn files_of_removed_volumes_are_counted_and_always_deleted() {
    let mut server = Server::start("vol-trash");
    create(&server, json!({"Name":"first"}), 201);
    let volume = server.base.join("volumes/first");
    for folder in 0..20 {
        fs::create_dir(volume.join(folder.to_string())).unwrap();
        for file in 0..200 {
            fs::write(volume.join(format!("{folder}/{file}")), b"x").unwrap();
        }
    }
    assert_eq!(
        server.call("POST", PRUNE_ALL, 200),
        json!({"VolumesDeleted":["first"],"SpaceReclaimed":4000})
    );
    trash_becomes_empty(&server);
    server.shutdown();
    // The next server finishes what a killed one did not.
    let left = server.base.join("volume-trash/first.1.1");
    fs::create_dir(&left).unwrap();
    fs::write(left.join("data"), b"x").unwrap();
    restart(&mut server, Stdio::inherit());
    trash_becomes_empty(&server);
    server.shutdown();
}

fn restart(server: &mut Server, log: impl Into<Stdio>) {
    server.process = Command::new(env!("CARGO_BIN_EXE_bolt"))
        .env("BOLT_HOME", &server.base)
        .env_remove("BOLT_CGROUP_PARENT")
        .args(["serve", "--socket"])
        .arg(server.base.join("api.sock"))
        .stderr(log)
        .spawn()
        .unwrap();
    until("the server answers", || {
        UnixStream::connect(server.base.join("api.sock")).is_ok()
    });
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timeout: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// While this lock is held, workers wait before they delete anything.
fn block_deletion(server: &Server) -> fs::File {
    let trash = server.base.join("volume-trash");
    let _ = fs::create_dir(&trash);
    let file = fs::File::open(trash).unwrap();
    // SAFETY: the descriptor is open, and closing it releases the lock.
    assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
    file
}

/// Kill the one worker of this server without a chance to clean up.
fn kill_worker(server: &Server) {
    let base = server.base.to_str().unwrap();
    let contains = |pid: i32, file: &str, text: &str| {
        fs::read(format!("/proc/{pid}/{file}"))
            .is_ok_and(|data| String::from_utf8_lossy(&data).contains(text))
    };
    let mut worker = None;
    until("a worker starts", || {
        worker = fs::read_dir("/proc")
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .find(|pid| {
                contains(*pid, "cmdline", "__purge-volumes") && contains(*pid, "environ", base)
            });
        worker.is_some()
    });
    // SAFETY: the worker waits for the lock that the test holds.
    assert_eq!(unsafe { libc::kill(worker.unwrap(), libc::SIGKILL) }, 0);
}

fn volume_with(server: &Server, name: &str, data: &str) {
    create(server, json!({"Name":name,"Labels":{"owner":"old"}}), 201);
    fs::write(server.base.join("volumes").join(name).join("file"), data).unwrap();
}

#[test]
fn a_removed_volume_is_gone_before_the_answer_and_after_a_crash() {
    let mut server = Server::start("vol-crash");
    volume_with(&server, "data", "old");
    volume_with(&server, "other", "old");
    let blocked = block_deletion(&server);
    server.call("DELETE", "/volumes/data", 204);
    assert_eq!(names(&server, json!({})), ["other"]);
    for method in ["GET", "DELETE"] {
        let reply = server.call(method, "/volumes/data", 404);
        assert_eq!(reply["message"], "get data: no such volume");
    }
    // A new volume by this name has neither the files nor the labels.
    let new = create(&server, json!({"Name":"data"}), 201);
    assert!(new["Labels"].as_object().is_none_or(|map| map.is_empty()));
    let file = server.base.join("volumes/data/file");
    assert!(!file.exists());
    fs::write(&file, "new").unwrap();
    server.call("DELETE", "/volumes/other", 204);
    // Nothing has been deleted yet. Kill everything at this point.
    kill_worker(&server);
    server.process.kill().unwrap();
    server.process.wait().unwrap();
    let left = fs::read_dir(server.base.join("volume-trash")).unwrap();
    assert_eq!(left.count(), 2);
    // A killed server leaves its socket, and the next one refuses that path.
    fs::remove_file(server.base.join("api.sock")).unwrap();
    restart(&mut server, Stdio::inherit());
    assert_eq!(names(&server, json!({})), ["data"]);
    drop(blocked);
    trash_becomes_empty(&server);
    assert_eq!(fs::read_to_string(file).unwrap(), "new");
    server.shutdown();
}

#[test]
fn prune_reports_only_what_was_deleted_and_a_killed_worker_is_replaced() {
    let mut server = Server::start("vol-worker");
    volume_with(&server, "first", "12345");
    let blocked = block_deletion(&server);
    let mut waiting = server.request("POST", PRUNE_ALL, "");
    until("the volume is removed", || {
        names(&server, json!({})).is_empty()
    });
    // There is no answer, and so no number, while the files still exist.
    waiting
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    assert!(waiting.read(&mut [0]).is_err());
    waiting
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    kill_worker(&server);
    let error = read_reply(waiting, 500);
    assert!(error["message"]
        .as_str()
        .unwrap()
        .contains("still take up space"));
    drop(blocked);
    // The same server deletes them, without another request.
    trash_becomes_empty(&server);
    volume_with(&server, "second", "1234567");
    let blocked = block_deletion(&server);
    let waiting = server.request("POST", PRUNE_ALL, "");
    until("the volume is removed", || {
        names(&server, json!({})).is_empty()
    });
    drop(blocked);
    assert_eq!(
        read_reply(waiting, 200),
        json!({"VolumesDeleted":["second"],"SpaceReclaimed":7})
    );
    server.shutdown();
}

#[test]
fn a_failed_deletion_is_logged_with_its_path_and_repeated() {
    let mut server = Server::start("vol-retry");
    server.shutdown();
    let log = server.base.join("log");
    restart(&mut server, fs::File::create(&log).unwrap());
    volume_with(&server, "data", "old");
    let blocked = block_deletion(&server);
    server.call("DELETE", "/volumes/data", 204);
    // Permissions do not stop the server, but a file in place of the directory
    // cannot be deleted like one.
    let trash = server.base.join("volume-trash");
    let item = fs::read_dir(&trash).unwrap().next().unwrap().unwrap();
    let (item, saved) = (item.path(), server.base.join("saved"));
    fs::rename(&item, &saved).unwrap();
    fs::write(&item, "").unwrap();
    drop(blocked);
    until("the failure is logged twice", || {
        let log = fs::read_to_string(&log).unwrap();
        log.contains("next attempt") && log.matches(item.to_str().unwrap()).count() >= 4
    });
    // Once the cause is gone, the next attempt deletes the volume's files.
    let blocked = block_deletion(&server);
    fs::remove_file(&item).unwrap();
    fs::rename(&saved, &item).unwrap();
    drop(blocked);
    trash_becomes_empty(&server);
    server.shutdown();
}

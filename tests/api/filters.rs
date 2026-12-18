//! Docker container discovery and creation-ordered job history.
use super::{docker, docker_command, Server};
use serde_json::{json, Value};

#[test]
fn bad_history_selectors_never_widen_a_query() {
    let mut server = Server::start("history-invalid");
    for (filters, status) in [
        (json!({"since":["missing"]}), 404),
        (json!({"before":["one","two"]}), 400),
        (json!({"before":{"worker":false}}), 400),
        (json!({"exited":["0","bad"]}), 400),
        (json!({"exited":[0]}), 400),
        (json!({"since":null}), 400),
        (json!({"ancestor":["demo@sha256:bad"]}), 400),
        (json!({"ancestor":["sha256:bad"]}), 400),
        (json!({"network":["^none"]}), 400),
        (json!({"publish":["80/sctp"]}), 400),
        (json!({"expose":["9000-8000"]}), 400),
    ] {
        server.call(
            "GET",
            &format!("/containers/json?filters={filters}"),
            status,
        );
    }
    server.shutdown();
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn exit_and_creation_filters_combine_before_the_limit() {
    let mut server = Server::with_demo("history");
    let create = |code, label| {
        let path = server.create_body(&json!({
            "Image":"demo","Cmd":["sh","-c",format!("exit {code}")],
            "Labels":{"part":label},"HostConfig":{"NetworkMode":"none"}
        }));
        path.strip_prefix("/containers/").unwrap().to_owned()
    };
    let first = create(0, "start");
    let good = create(0, "worker");
    let failed = create(17, "worker");
    let other = create(17, "other");
    let unstarted = create(0, "worker");
    let last = create(0, "end");
    // Reverse the completion order. Check that zero is an actual exit code
    // and cannot match a never-started record's inspect default.
    for (id, code) in [(&other, 17), (&failed, 17), (&good, 0)] {
        server.call("POST", &format!("/containers/{id}/start"), 204);
        assert_eq!(
            server.call("POST", &format!("/containers/{id}/wait"), 200)["StatusCode"],
            code
        );
    }
    let list = |options: &str, filters: Value| {
        let url = format!("/v1.44/containers/json?{options}filters={filters}");
        server
            .call("GET", &url, 200)
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["Id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert!(list("", json!({"exited":["17"]})).is_empty());
    assert_eq!(
        list("all=1&", json!({"exited":{"0":true}})),
        [good.as_str()]
    );
    assert_eq!(
        list("", json!({"status":["exited"],"exited":["17","0"]})),
        [other.as_str(), failed.as_str(), good.as_str()]
    );
    assert_eq!(
        list("all=1&", json!({"before":[&failed[..12]],"since":[first]})),
        [good.as_str()]
    );
    assert_eq!(
        list("all=1&", json!({"since":[other],"before":[last]})),
        [unstarted.as_str()]
    );
    assert!(list("all=1&", json!({"since":[last],"before":[first]})).is_empty());
    let generated = format!("bolt-{}", &first[..12]);
    server.call(
        "POST",
        &format!("/containers/{first}/rename?name=start"),
        204,
    );
    server.call("POST", &format!("/containers/{last}/rename?name=end"), 204);
    let filtered = json!({
        "since":{"/start":true},"before":{"end":true},
        "exited":{"0":true,"17":true},"label":{"part=worker":true}
    });
    assert_eq!(list("limit=1&", filtered.clone()), [failed.as_str()]);
    assert_eq!(
        list("all=1&", filtered.clone()),
        [failed.as_str(), good.as_str()]
    );
    let by_old_name = json!({"since":[generated]});
    server.call(
        "GET",
        &format!("/containers/json?filters={by_old_name}"),
        404,
    );
    if docker_command(&server, &[]).is_some() {
        let output = docker(
            &server,
            &[
                "ps",
                "-aq",
                "--no-trunc",
                "--filter",
                "since=/start",
                "--filter",
                "before=end",
                "--filter",
                "exited=0",
                "--filter",
                "exited=17",
                "--filter",
                "label=part=worker",
            ],
        );
        assert_eq!(
            output.lines().collect::<Vec<_>>(),
            [failed.as_str(), good.as_str()]
        );
    }
    server.call("DELETE", &format!("/containers/{last}"), 204);
    server.call(
        "GET",
        &format!("/containers/json?all=1&filters={filtered}"),
        404,
    );
    for id in [first, good, failed, other, unstarted] {
        server.call("DELETE", &format!("/containers/{id}"), 204);
    }
    server.shutdown();
}

#[test]
fn discovery_filters_resolve_local_aliases_and_reassigned_tags_before_limit() {
    use std::fs;
    let mut server = Server::start("discovery");
    let old = "a".repeat(64);
    let new = "b".repeat(64);
    for digest in [&old, &new] {
        fs::create_dir_all(server.base.join("images").join(digest)).unwrap();
    }
    let tags = server.base.join("tags");
    fs::create_dir_all(&tags).unwrap();
    fs::write(tags.join("demo"), &old).unwrap();
    fs::write(tags.join("alias:v1"), &old).unwrap();
    fs::write(tags.join("stable:latest"), &old).unwrap();
    fs::write(tags.join("sha256:dev"), &old).unwrap();
    fs::write(tags.join("sha256:bbbbbbbbbbbb"), &old).unwrap();
    let first = server.create_body(&json!({
        "Image":"demo", "Cmd":["true"], "ExposedPorts":{"8080/tcp":{}},
        "HostConfig":{"NetworkMode":"none"}
    }));
    fs::write(tags.join("demo"), &new).unwrap();
    let second = server.create(
        &["true"],
        json!({
            "NetworkMode":"bolt-loopback",
            "PortBindings":{"9090/tcp":[{"HostIp":"127.0.0.1","HostPort":"9999"}]}
        }),
    );
    let list = |filters: Value| {
        let url = format!("/containers/json?all=1&limit=1&filters={filters}");
        let rows = server.call("GET", &url, 200);
        rows.as_array()
            .unwrap()
            .first()
            .map(|row| format!("/containers/{}", row["Id"].as_str().unwrap()))
    };
    for filters in [
        json!({"ancestor":{"alias:v1":true},"network":["none"],"expose":["8079-8080/tcp"]}),
        json!({"ancestor":["missing",&old[..12]]}),
        json!({"ancestor":["sha256:dev"]}),
        json!({"ancestor":["stable"]}),
        json!({"ancestor":["sha256:bbbbbbbbbbbb"]}),
        json!({"ancestor":[format!("sha256:{old}")]}),
        json!({"ancestor":[old]}),
    ] {
        assert_eq!(list(filters).as_ref(), Some(&first));
    }
    assert_eq!(
        list(json!({"ancestor":["demo"],"network":["bolt-loopback"],"expose":["9090"]})).as_ref(),
        Some(&second)
    );
    fs::create_dir_all(server.base.join("pending")).unwrap();
    fs::write(server.base.join("pending").join(&old[..12]), "reserved").unwrap();
    for filters in [
        json!({"ancestor":[&old[..12]]}),
        json!({"ancestor":["missing"]}),
        json!({"ancestor":["alias:v1"],"network":["bolt-loopback"]}),
        json!({"network":["loopback"]}),
        json!({"publish":["9999"]}),
    ] {
        assert_eq!(list(filters), None);
    }
    if docker_command(&server, &[]).is_some() {
        let output = docker(
            &server,
            &[
                "ps",
                "-aq",
                "--no-trunc",
                "--filter",
                "ancestor=alias:v1",
                "--filter",
                "network=none",
                "--filter",
                "expose=8080/tcp",
            ],
        );
        assert_eq!(format!("/containers/{}", output.trim()), first);
    }
    for path in [first, second] {
        server.call("DELETE", &path, 204);
    }
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux rootless networking"]
fn publish_filter_tracks_the_assigned_host_port() {
    let mut server = Server::with_demo("publish-filter");
    let path = server.create(
        &["sleep", "30"],
        json!({
            "NetworkMode":"bolt-loopback",
            "PortBindings":{"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":"0"}]}
        }),
    );
    server.call("POST", &format!("{path}/start"), 204);
    let inspect = server.call("GET", &format!("{path}/json"), 200);
    let host = &inspect["NetworkSettings"]["Ports"]["8080/tcp"][0]["HostPort"];
    assert_ne!(host, "0");
    let filters = json!({"publish":[host]});
    let url = format!("/containers/json?all=1&filters={filters}");
    assert_eq!(server.call("GET", &url, 200)[0]["Id"], inspect["Id"]);
    server.call("POST", &format!("{path}/kill"), 204);
    server.call("POST", &format!("{path}/wait"), 200);
    assert_eq!(server.call("GET", &url, 200), json!([]));
    server.call("DELETE", &path, 204);
    server.shutdown();
}

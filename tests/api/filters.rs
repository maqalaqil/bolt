//! Docker job history is ordered by creation, independent of launch or exit.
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

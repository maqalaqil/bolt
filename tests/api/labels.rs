//! Exercise Docker's container metadata and the project/service selectors
//! used for discovery, independently of network and health-check support.
use super::{docker, docker_command, events::until, read_reply, Server};
use serde_json::json;
use std::time::Duration;

#[test]
fn reject_ambiguous_labels_and_selectors_before_lookup() {
    let mut server = Server::start("labels-invalid");
    let create = |fields: &str, status| {
        let body = format!(
            r#"{{"Image":"absent","Cmd":["true"],"HostConfig":{{"NetworkMode":"none"}},{fields}}}"#
        );
        read_reply(server.request("POST", "/containers/create", &body), status);
    };
    for fields in [
        r#""Labels":{"team":false}"#,
        r#""Labels":{"a":"x","\u0061":"y"}"#,
        r#""Labels":{"bad":1},"Labels":{}"#,
        r#""Labels":null,"Lab\u0065ls":null"#,
        r#""Labels":{"":"value"}"#,
        r#""Labels":{"team":"a\u0000b"}"#,
    ] {
        create(fields, 400);
    }
    for labels in ["null", "{}", r#"{"owner":""}"#] {
        create(&format!(r#""Labels":{labels}"#), 404);
    }
    for filters in [
        r#"{"label":["=value"]}"#,
        r#"{"label":["x"],"label":["y"]}"#,
        r#"{"label":{"project":false,"project":true}}"#,
        r#"{"label!":["project"]}"#,
    ] {
        server.call("GET", &format!("/containers/json?filters={filters}"), 400);
    }
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS"]
fn labels_match_project_and_service_before_limit_and_survive_rename() {
    let mut server = Server::with_demo("labels-project");
    let create = |project, service| {
        let labels = json!({
            "com.docker.compose.project":project,
            "com.docker.compose.service":service,
            "com.docker.compose.config-hash":"abc",
            "marker":"","note":"a+b & c=d","name":"kept"
        });
        let path = server.create_body(&json!({
            "Image":"demo","Cmd":["true"],"Labels":labels,
            "HostConfig":{"NetworkMode":"none"}
        }));
        (path, labels)
    };
    let (web, labels) = create("lab", "web");
    let (db, _) = create("lab", "db");
    let (other, _) = create("other", "web");
    let unrelated = server.create_body(&json!({
        "Image":"demo","Cmd":["true"],"Labels":{"com.docker.compose.project":"lab"},
        "HostConfig":{"NetworkMode":"none"}
    }));
    server.call("POST", &format!("{web}/rename?name=web-1"), 204);
    let inspect = server.call("GET", "/containers/web-1/json", 200);
    assert_eq!(inspect["Config"]["Labels"], labels);
    let list = |args: &str| server.call("GET", &format!("/containers/json?{args}"), 200);
    // Discovery requests from Docker Compose 5.1.1, after URL decoding.
    let projects = list(
        r#"all=1&filters={"label":{"com.docker.compose.config-hash":true,"com.docker.compose.project":true}}"#,
    );
    assert_eq!(projects.as_array().unwrap().len(), 3);
    let services = list(
        r#"all=1&filters={"label":{"com.docker.compose.config-hash":true,"com.docker.compose.project=lab":true}}"#,
    );
    assert_eq!(services.as_array().unwrap().len(), 2);
    assert_eq!(services[0]["Labels"]["com.docker.compose.service"], "db");
    assert_eq!(services[1]["Id"], inspect["Id"]);
    let selector = r#"filters={"label":{"com.docker.compose.project=lab":true,"com.docker.compose.service=web":true,"com.docker.compose.config-hash":true}}"#;
    assert_eq!(list(selector), json!([]));
    let rows = list(&format!("limit=1&{selector}"));
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["Id"], inspect["Id"]);
    assert_eq!(rows[0]["Labels"], labels);
    let by_value = r#"filters={"label":["marker=","note=a%2Bb+%26+c%3Dd"],"name":["^web-1$"],"status":["created"]}"#;
    assert_eq!(list(by_value), rows);
    assert_eq!(list(r#"all=1&filters={"label":["marker=no"]}"#), json!([]));
    for path in [web, db, other, unrelated] {
        server.call("DELETE", &path, 204);
    }
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and Linux user namespaces"]
fn docker_labels_discover_jobs_and_filter_events_after_removal() {
    let mut server = Server::with_demo("labels-cli");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let project = "com.docker.compose.project=lab";
    let service = "com.docker.compose.service=web";
    let id = docker(
        &server,
        &[
            "run",
            "-d",
            "--pull",
            "never",
            "--network",
            "none",
            "--name",
            "labels-web",
            "--label",
            project,
            "--label",
            service,
            "--label",
            "marker=",
            "--label",
            "note=x=y",
            "demo",
            "sh",
            "-ec",
            "exit 17",
        ],
    );
    assert_eq!(docker(&server, &["wait", id.trim()]).trim(), "17");
    let other = server.create_body(&json!({
        "Image":"demo","Cmd":["true"],"Labels":{"com.docker.compose.project":"lab"},
        "HostConfig":{"NetworkMode":"none"}
    }));
    let found = docker(
        &server,
        &[
            "ps",
            "-a",
            "--filter",
            &format!("label={project}"),
            "--filter",
            &format!("label={service}"),
            "--filter",
            "label=marker",
            "--format",
            r#"{{.Names}} {{.Label "note"}}"#,
        ],
    );
    assert_eq!(found.trim(), "labels-web x=y");
    let inspected = docker(
        &server,
        &[
            "container",
            "inspect",
            "--format",
            r#"{{index .Config.Labels "com.docker.compose.service"}}"#,
            id.trim(),
        ],
    );
    assert_eq!(inspected.trim(), "web");
    docker(&server, &["rm", id.trim()]);
    server.call("DELETE", &other, 204);
    let history = docker(
        &server,
        &[
            "events",
            "--since",
            "1h",
            "--until",
            &until(Duration::ZERO),
            "--filter",
            "type=container",
            "--filter",
            "event=destroy",
            "--filter",
            &format!("label={project}"),
            "--filter",
            &format!("label={service}"),
            "--format",
            "{{.Actor.Attributes.name}} {{.Actor.Attributes.note}}",
        ],
    );
    assert_eq!(history.trim(), "labels-web x=y");
    server.shutdown();
}

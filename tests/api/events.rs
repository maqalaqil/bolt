//! Docker's event API must preserve lifecycle order even when the container
//! record disappears before a client reads the last event.
use super::{docker_command, finish_live, read_chunk, read_reply, Server};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read},
    os::unix::net::UnixStream,
    process::Stdio,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn subscribe(server: &Server, query: &str) -> BufReader<UnixStream> {
    let socket = server.request("GET", &format!("/v1.44/events{query}"), "");
    let mut reader = BufReader::new(socket);
    let mut header = String::new();
    while !header.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut header).unwrap(), 0);
    }
    assert!(header.starts_with("HTTP/1.1 200 OK"), "{header}");
    assert!(
        header.contains("Transfer-Encoding: chunked")
            && header.contains("Content-Type: application/json")
    );
    reader
}

fn next(stream: &mut BufReader<UnixStream>, action: &str, id: &str) -> Value {
    let bytes = read_chunk(stream);
    assert!(bytes.ends_with(b"\n"));
    let row: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(row["Type"], "container");
    assert_eq!(row["scope"], "local");
    assert_eq!(row["Action"], action, "{row}");
    assert_eq!(row["Actor"]["ID"], id);
    assert_eq!(row["Actor"]["Attributes"]["image"], "demo");
    assert_eq!(
        row["timeNano"].as_u64().unwrap() / 1_000_000_000,
        row["time"]
    );
    row
}

pub(super) fn until(offset: Duration) -> String {
    let at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + offset;
    format!("{}.{:09}", at.as_secs(), at.subsec_nanos())
}

#[test]
fn invalid_event_requests_and_empty_until() {
    let mut server = Server::start("events-bad");
    for query in [
        "since=2&until=1",
        "since=-1",
        "since=0&since=0",
        "until=1.1234567890",
        "until=9223372036.854775808",
        "since=x",
        "filters=%",
        "filters=[]",
        r#"filters={"container":[""]}"#,
        r#"filters={"event":[]}"#,
        r#"filters={"label":["=bad"]}"#,
        r#"filters={"label":{"name":false,"name":true}}"#,
        r#"filters={"label":["a"],"label":["b"]}"#,
        r#"filters={"event":{"die":false}}"#,
        "stream=1",
    ] {
        read_reply(server.request("GET", &format!("/events?{query}"), ""), 400);
    }
    let mut reader = subscribe(
        &server,
        &format!("?until={}", until(Duration::from_millis(40))),
    );
    assert!(read_chunk(&mut reader).is_empty());
    assert_eq!(reader.read(&mut [0]).unwrap(), 0);
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn stream_replay_rename_and_automatic_cleanup() {
    let mut server = Server::with_demo("events-clean");
    let old = server.create(&["true"], json!({"NetworkMode":"none"}));
    let mut live = subscribe(&server, r#"?filters={"label":["project=demo","service"]}"#);
    let other = server.create_body(&json!({
        "Image":"demo","Cmd":["true"],"Labels":{"project":"demo"},
        "HostConfig":{"NetworkMode":"none"}
    }));
    let job = server.create_body(&json!({
        "Image":"demo","Cmd":["sh","-c","exit 17"],
        "Labels":{"project":"demo","service":"web","name":"wrong","exitCode":"0"},
        "HostConfig":{"NetworkMode":"none","AutoRemove":true}
    }));
    let id = job.rsplit('/').next().unwrap();
    let original = format!("bolt-{}", &id[..12]);
    let created = next(&mut live, "create", id);
    assert_eq!(created["Actor"]["Attributes"]["name"], original);
    assert_eq!(created["Actor"]["Attributes"]["service"], "web");
    assert!(created["Actor"]["Attributes"].get("exitCode").is_none());
    server.call("POST", &format!("{job}/rename?name=events-new"), 204);
    let renamed = next(&mut live, "rename", id);
    assert_eq!(renamed["Actor"]["Attributes"]["name"], "events-new");
    assert_eq!(
        renamed["Actor"]["Attributes"]["oldName"],
        format!("/{original}")
    );
    let waiter = server.subscribe(&job, "removed");
    server.call("POST", &format!("{job}/start"), 204);
    let exit: Value = serde_json::from_reader(waiter).unwrap();
    assert_eq!(exit["StatusCode"], 17);
    server.call("GET", &format!("{job}/json"), 404);
    next(&mut live, "start", id);
    let died = next(&mut live, "die", id);
    assert_eq!(died["Actor"]["Attributes"]["exitCode"], "17");
    next(&mut live, "destroy", id);
    drop(live);

    let filters = json!({"container":[&id[..12]],"type":["container"],"event":{"create":true,"die":true},
               "label":{"service=web":true,"project=demo":true}});
    let mut history = subscribe(
        &server,
        &format!("?since=0&until={}&filters={filters}", until(Duration::ZERO)),
    );
    assert_eq!(next(&mut history, "create", id), created);
    assert_eq!(next(&mut history, "die", id), died);
    assert!(read_chunk(&mut history).is_empty());
    server.call("DELETE", &old, 204);
    server.call("DELETE", &other, 204);
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn stop_appears_after_exit_and_only_once() {
    let mut server = Server::with_demo("events-stop");
    let job = server.launch(&["sleep", "45"]);
    let id = job.rsplit('/').next().unwrap();
    let mut stream = subscribe(&server, r#"?filters={"image":["demo"]}"#);
    server.call("POST", &format!("{job}/stop?t=0"), 204);
    server.call("POST", &format!("{job}/stop"), 304);
    server.call("DELETE", &job, 204);
    let kill = next(&mut stream, "kill", id);
    assert_eq!(kill["Actor"]["Attributes"]["signal"], "9");
    next(&mut stream, "die", id);
    next(&mut stream, "stop", id);
    next(&mut stream, "destroy", id);
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and Linux user namespaces"]
fn docker_events_filters_actions_and_historical_names() {
    let mut server = Server::with_demo("events-docker");
    let Some(mut cli) = docker_command(
        &server,
        &[
            "events",
            "--since",
            "1h",
            "--filter",
            "type=container",
            "--filter",
            "container=event-demo",
            "--filter",
            "event=start",
            "--filter",
            "event=die",
            "--format",
            "{{.Action}} {{.Actor.Attributes.name}}",
        ],
    ) else {
        return;
    };
    let job = server.create(&["true"], json!({"NetworkMode":"none"}));
    server.call("POST", &format!("{job}/rename?name=event-demo"), 204);
    server.call("POST", &format!("{job}/start"), 204);
    server.call("POST", &format!("{job}/wait"), 200);
    server.call("DELETE", &job, 204);
    let other = server.launch(&["true"]);
    server.call("POST", &format!("{other}/wait"), 200);
    let result = finish_live(
        cli.args(["--until", &until(Duration::ZERO)])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "start event-demo\ndie event-demo\n"
    );
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS"]
fn explicit_and_implicit_volumes_emit_one_event_per_change() {
    let mut server = Server::with_demo("events-volume");
    let mut reader = subscribe(
        &server,
        r#"?filters={"type":["volume"],"volume":["cache-"]}"#,
    );
    for name in ["unrelated", "cache-a", "cache-a"] {
        read_reply(
            server.request("POST", "/volumes/create", &json!({"Name":name}).to_string()),
            201,
        );
    }
    let job = server.create(
        &["true"],
        json!({"NetworkMode":"none","Binds":["cache-b:/data"]}),
    );
    server.call("DELETE", "/volumes/cache-b", 409);
    server.call("DELETE", &job, 204);
    server.call("DELETE", "/volumes/cache-a", 204);
    server.call("DELETE", "/volumes/cache-a?force=true", 204);
    server.call("DELETE", "/volumes/cache-b", 204);
    for (name, action) in [
        ("cache-a", "create"),
        ("cache-b", "create"),
        ("cache-a", "destroy"),
        ("cache-b", "destroy"),
    ] {
        let event: Value = serde_json::from_slice(&read_chunk(&mut reader)).unwrap();
        assert_eq!(event["Actor"]["ID"], name, "{event}");
        assert_eq!(event["Actor"]["Attributes"]["driver"], "local");
        assert_eq!(event["Action"], action);
        assert_eq!(event["Type"], "volume");
    }
    server.shutdown();
}

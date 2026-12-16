//! What an image declares reaches its containers and Docker's commands.
use super::*;
use serde_json::{json, Value};

/// Tag the demo image again with other settings.
fn declare(server: &Server, tag: &str, metadata: Value) {
    let root = fs::read_to_string(server.base.join("tags/demo")).unwrap();
    let config = json!({
        "Entrypoint":[], "Cmd":["sh", "-c", "trap 'exit 7' INT; while :; do sleep 0.1; done"],
        "Env":[], "WorkingDir":"", "User":"", "Metadata":metadata
    });
    let record = json!({"version":1, "rootfs":root.trim(), "config":config});
    fs::write(server.base.join("tags").join(tag), record.to_string()).unwrap();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS, Linux user namespaces and mount_setattr"]
fn containers_start_with_what_their_image_declares() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo_options("metadata", &[]);
    let metadata = json!({
        "Volumes":["/data", "/etc/apk"], "ExposedPorts":["80/tcp", "53/udp"], "StopSignal":"INT",
        "Labels":{"tier":"web", "long":"x".repeat(20_000)},
        "Healthcheck":{"Test":["CMD", "test", "-e", "/data/ok"], "Interval":50_000_000}
    });
    declare(&server, "service", metadata);
    let shape = "{{json .Config.Volumes}} {{json .Config.ExposedPorts}} {{.Config.StopSignal}} \
        {{.Config.Labels.tier}} {{json .Config.Healthcheck.Test}}";
    let expected = "{\"/data\":{},\"/etc/apk\":{}} {\"53/udp\":{},\"80/tcp\":{}} INT web \
        [\"CMD\",\"test\",\"-e\",\"/data/ok\"]\n";
    assert_eq!(
        docker(&server, &["image", "inspect", "-f", shape, "service"]),
        expected
    );
    let run = "run -d --name one --network none --pull never -v own:/data service";
    docker(&server, &run.split(' ').collect::<Vec<_>>());
    assert_eq!(docker(&server, &["inspect", "-f", shape, "one"]), expected);
    let listed = ["ps", "-q", "--filter", "label=tier=web"];
    assert_eq!(docker(&server, &listed).lines().count(), 1);
    // Another mount took the place of one volume. The other has the files of
    // the image and belongs to the container.
    let volumes = docker(&server, &["volume", "ls", "-q"]);
    let names: Vec<_> = volumes.lines().collect();
    assert!(names.len() == 2 && names.contains(&"own"), "{volumes}");
    let generated = names.iter().find(|name| **name != "own").unwrap();
    assert!(server
        .base
        .join("volumes")
        .join(generated)
        .join("world")
        .exists());
    wait_for(&server, "one", "unhealthy");
    fs::write(server.base.join("volumes/own/ok"), "").unwrap();
    wait_for(&server, "one", "healthy");
    docker(&server, &["stop", "-t", "10", "one"]);
    let code = docker(&server, &["inspect", "-f", "{{.State.ExitCode}}", "one"]);
    assert_eq!(code, "7\n");
    docker(&server, &["rm", "-v", "one"]);
    assert_eq!(docker(&server, &["volume", "ls", "-q"]), "own\n");
    // Options of the command win.
    let create = "create --name two --network none --pull never --no-healthcheck \
        --stop-signal KILL --label tier=db service true";
    docker(&server, &create.split_whitespace().collect::<Vec<_>>());
    assert_eq!(
        docker(&server, &["inspect", "-f", shape, "two"]),
        expected
            .replace("INT web", "KILL db")
            .replace("\"CMD\",\"test\",\"-e\",\"/data/ok\"", "\"NONE\"")
    );
    docker(&server, &["rm", "-v", "two"]);
    server.shutdown();
}

fn wait_for(server: &Server, name: &str, status: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let details = server.call("GET", &format!("/containers/{name}/json"), 200);
        let health = &details["State"]["Health"];
        if health["Status"] == status {
            return;
        }
        assert!(Instant::now() < deadline, "{health}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS"]
fn an_unusable_declaration_fails_the_create_request_with_its_reason() {
    let mut server = Server::with_demo_options("metadata-bad", &[]);
    for (metadata, reason) in [
        (json!({"StopSignal":"SIGNOPE"}), "SIGNOPE"),
        (json!({"Volumes":["/proc/x"]}), "/proc/x"),
    ] {
        declare(&server, "bad", metadata);
        let body = json!({"Image":"bad", "HostConfig":{"NetworkMode":"none"}}).to_string();
        let reply = read_reply(server.request("POST", "/containers/create", &body), 400);
        let message = reply["message"].as_str().unwrap();
        assert!(message.contains(reason), "{message}");
    }
    let list = server.call("GET", "/volumes", 200);
    assert_eq!(list["Volumes"], json!([]));
    server.shutdown();
}

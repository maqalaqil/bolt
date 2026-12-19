//! Create requests recorded from the Docker CLI, Compose and Docker SDKs. Each
//! must start a job even though it spells out dozens of default settings.
use super::{docker, docker_command, read_reply, Server};
use serde_json::{json, Value};

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn recorded_client_requests_start_jobs() {
    let mut server = Server::with_demo("clients");
    for (client, body) in [
        ("cli", include_str!("clients/docker-cli.json")),
        ("terminal", include_str!("clients/docker-cli-terminal.json")),
        ("compose", include_str!("clients/docker-compose.json")),
        ("python", include_str!("clients/docker-py.json")),
        ("dockerode", include_str!("clients/dockerode.json")),
        ("go", include_str!("clients/docker-go.json")),
        (
            "testcontainers",
            include_str!("clients/testcontainers-node.json"),
        ),
        (
            "testcontainers-java",
            include_str!("clients/testcontainers-java.json"),
        ),
    ] {
        let mut body: Value = serde_json::from_str(body).unwrap();
        // These clients leave the network to the server. Stay offline here.
        if body["HostConfig"]["NetworkMode"] != "none" {
            body["HostConfig"]["NetworkMode"] = json!("none");
            body.as_object_mut().unwrap().remove("NetworkingConfig");
        }
        body["HostConfig"]["AutoRemove"] = json!(false);
        let path = format!("/containers/create?name={client}&Image=demo&Cmd=true");
        read_reply(server.request("POST", &path, &body.to_string()), 201);
        let job = format!("/containers/{client}");
        server.call("POST", &format!("{job}/start"), 204);
        let exit = server.call("POST", &format!("{job}/wait"), 200);
        assert_eq!(exit["StatusCode"], 0, "{client}");
        server.call("DELETE", &job, 204);
    }
    server.shutdown();
}

/// The forms in which the Python and Node.js SDKs send other requests.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn sdk_spellings_of_queries_and_bodies() {
    let mut server = Server::with_demo("sdk");
    let exec = r#"{"Container":"job","User":"","Privileged":false,"Tty":false,
        "AttachStdin":false,"AttachStdout":true,"AttachStderr":true,"Cmd":["true"]}"#;
    let call =
        |path: &str, body: &str, code: u16| read_reply(server.request("POST", path, body), code);
    let body = r#"{"Image":"demo","Cmd":["sleep","60"],"HostConfig":{"NetworkMode":"none"}}"#;
    for _ in 0..10 {
        call("/containers/create?name=job", body, 201);
        call("/containers/job/start", "{}", 204);
        // Nothing waits for the command between these two requests.
        let id = call("/containers/job/exec", exec, 201)["Id"].clone();
        let id = id.as_str().unwrap();
        call(
            &format!("/exec/{id}/start"),
            r#"{"Detach":true,"Tty":false}"#,
            200,
        );
        call("/containers/job/stop?t=0", r#"{"t":1}"#, 400);
        call("/containers/job/restart?t=0", r#"{"t":0}"#, 204);
        call("/containers/job/stop?t=0", r#"{"t":0}"#, 204);
        server.call("DELETE", "/containers/job?v=False&link=True", 400);
        server.call(
            "DELETE",
            "/containers/job?v=False&link=False&force=False",
            204,
        );
    }
    let images = server.call("GET", "/images/json?only_ids=0&all=0", 200);
    assert_eq!(images.as_array().unwrap().len(), 1);
    server.call("GET", "/images/json?only_ids=1", 400);
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and Linux user namespaces"]
fn docker_cli_accepts_the_native_platform_and_names_unsupported_options() {
    let mut server = Server::with_demo("cli-options");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let native = if cfg!(target_arch = "aarch64") {
        "linux/arm64"
    } else {
        "linux/amd64"
    };
    let record = server.base.join("id");
    let record = record.to_str().unwrap();
    let options = ["run", "--rm", "--pull=never", "--network=none"];
    let mut run = options.to_vec();
    run.extend(["--platform", native, "--cidfile", record, "--ipc=private"]);
    run.extend(["--log-driver=json-file", "demo", "echo", "ok"]);
    assert_eq!(docker(&server, &run), "ok\n");
    for (option, field) in [
        ("--oom-score-adj=100", "OomScoreAdj"),
        ("--platform=linux/s390x", "platform"),
    ] {
        let mut args = options.to_vec();
        args.extend([option, "demo", "true"]);
        let output = docker_command(&server, &args).unwrap().output().unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && error.contains(field), "{error}");
    }
    server.shutdown();
}

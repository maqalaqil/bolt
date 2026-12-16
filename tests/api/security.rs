//! Security options of the Docker CLI reach the container and its inspection.
use super::{docker, docker_command, read_reply, Server};
use std::fs;

#[test]
fn invalid_security_options_fail_before_image_lookup() {
    let mut server = Server::start("bad-security");
    for option in [
        "seccomp=/etc/profile.json",
        "seccomp={\"defaultAction\":\"SCMP_ACT_NOTIFY\"}",
        "seccomp",
        "unknown=value",
    ] {
        let request = serde_json::json!({
            "Image": "missing",
            "HostConfig": {"NetworkMode": "none", "SecurityOpt": [option]}
        });
        read_reply(
            server.request("POST", "/containers/create", &request.to_string()),
            400,
        );
    }
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI and native rootfs"]
fn docker_selects_the_system_call_filter() {
    let mut server = Server::with_demo("seccomp");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let profile = server.base.join("profile.json");
    fs::write(
        &profile,
        r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[
            {"names":["unshare"],"action":"SCMP_ACT_ERRNO","errnoRet":28}]}"#,
    )
    .unwrap();
    let custom = format!("seccomp={}", profile.display());
    let nest = "unshare -U echo nested 2>&1 | sed 's/.*: //'";
    for (option, expected) in [
        ("seccomp=builtin", "Operation not permitted\n"),
        ("seccomp=unconfined", "nested\n"),
        (custom.as_str(), "No space left on device\n"),
    ] {
        let common = ["run", "-d", "--network", "none", "--pull", "never"];
        let command = ["--security-opt", option, "demo", "sleep", "300"];
        let id = docker(&server, &[&common[..], &command].concat());
        let id = id.trim();
        for exec in [&["exec"][..], &["exec", "--privileged"]] {
            let reply = docker(&server, &[exec, &[id, "sh", "-c", nest]].concat());
            assert_eq!(reply, expected, "{exec:?} {option}");
        }
        let details = server.call("GET", &format!("/containers/{id}/json"), 200);
        let options = &details["HostConfig"]["SecurityOpt"];
        match option {
            "seccomp=builtin" => assert!(options.is_null(), "{options}"),
            "seccomp=unconfined" => assert_eq!(options[0], option),
            _ => assert!(options[0].as_str().unwrap().starts_with("seccomp={")),
        }
        docker(&server, &["rm", "-f", id]);
    }
    server.shutdown();
}

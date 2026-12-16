//! Security options of the Docker CLI reach the container and its inspection.
#[path = "../common/paths.rs"]
mod paths;

use super::{docker, docker_command, read_reply, Server};
use serde_json::{json, Value};
use std::{fs, process::Command};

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

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS"]
fn created_containers_protect_the_same_kernel_paths_as_run() {
    let mut server = Server::with_demo("paths");
    let run = Command::new(env!("CARGO_BIN_EXE_bolt"))
        .env("BOLT_HOME", &server.base)
        .args(["run", "demo", "sh", "-c", paths::MOUNTS])
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
    let mounts = String::from_utf8(run.stdout).unwrap();
    assert!(mounts.contains("/proc/keys "), "{mounts}");

    let script = format!("{}\n{}", paths::MOUNTS, paths::CHECK);
    let start = |host: Value| {
        let job = server.create(&["sh", "-c", &script], host);
        let mut exit = server.next_exit(&job);
        server.call("POST", &format!("{job}/start"), 204);
        std::io::Read::read_to_end(&mut exit, &mut Vec::new()).unwrap();
        let [out, err] = server.logs(&job, "stdout=1&stderr=1", false);
        assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
        let details = server.call("GET", &format!("{job}/json"), 200);
        let count = |key: &str| details["HostConfig"][key].as_array().unwrap().len();
        let listed = (count("MaskedPaths"), count("ReadonlyPaths"));
        (String::from_utf8(out).unwrap(), listed)
    };
    // Docker's clients leave the lists out or send null.
    let expected = (mounts + paths::PROTECTED, (12, 5));
    for host in [
        json!({"NetworkMode": "none"}),
        json!({"NetworkMode": "none", "MaskedPaths": null, "ReadonlyPaths": null}),
        json!({"NetworkMode": "none", "ReadonlyRootfs": true}),
    ] {
        assert_eq!(start(host.clone()), expected, "{host}");
    }
    let open = json!({"NetworkMode": "none", "MaskedPaths": [], "ReadonlyPaths": []});
    let (out, listed) = start(open);
    assert!(out.contains("reads interrupts"), "{out}");
    assert_eq!(listed, (0, 0));
    server.shutdown();
}

//! Check discovery through a private socket, with no host Docker daemon.
use super::{block_pull, docker, docker_command, pending_pulls, read_reply, Server};
use serde_json::json;
use std::fs;

#[test]
fn info_reports_materialized_images_and_created_jobs_without_host_identity() {
    let mut server = Server::start("info");
    let _lock = block_pull(&server, "pending");
    let empty = server.call("GET", "/info", 200);
    assert_eq!(empty["Images"], 0);
    assert_eq!(empty["Containers"], 0);
    assert_eq!(empty["ServerVersion"], env!("CARGO_PKG_VERSION"));
    assert_eq!(empty["OSType"], "linux");
    assert_eq!(
        (&empty["Debug"], &empty["ExperimentalBuild"]),
        (&json!(false), &json!(false))
    );
    assert_eq!(empty["Architecture"], std::env::consts::ARCH);
    assert!(empty["NCPU"].as_u64().unwrap() > 0);
    assert!(empty["MemTotal"].as_u64().unwrap() > 0);
    assert_eq!(
        empty["KernelVersion"],
        fs::read_to_string("/proc/sys/kernel/osrelease")
            .unwrap()
            .trim()
    );
    for key in ["ID", "Name", "DockerRootDir", "Labels", "RegistryConfig"] {
        assert!(empty.get(key).is_none());
    }
    server.call("GET", "/info?unknown=1", 400);
    read_reply(server.request("GET", "/info", "{}"), 400);

    let digest = "a".repeat(64);
    for dir in ["tags", "layers", "images"] {
        fs::create_dir_all(server.base.join(dir)).unwrap();
    }
    fs::create_dir_all(server.base.join("images").join(&digest)).unwrap();
    fs::write(server.base.join("layers").join(&digest), &digest).unwrap();
    for tag in ["demo", "private-alias"] {
        fs::write(server.base.join("tags").join(tag), &digest).unwrap();
    }
    let job = server.create(&["true"], json!({"NetworkMode":"none"}));
    let info = server.call("GET", "/v1.44/info", 200);
    assert_eq!(info["Images"], 1);
    assert_eq!(info["Containers"], 1);
    assert_eq!(info["ContainersStopped"], 1);
    assert_eq!(info["ContainersRunning"], 0);
    assert_eq!(info["ContainersPaused"], 0);
    assert!(!info.to_string().contains("private-alias"));
    assert!(!info.to_string().contains(server.base.to_str().unwrap()));
    assert_eq!(pending_pulls(&server), 0);
    server.call("DELETE", &job, 204);
    assert_eq!(server.call("GET", "/info", 200)["Containers"], 0);

    fs::write(server.base.join("tags/private-alias"), "invalid").unwrap();
    let err = server.call("GET", "/info", 500).to_string();
    assert!(!err.contains("private-alias"));
    assert!(!err.contains(server.base.to_str().unwrap()));
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and Linux user namespaces"]
fn docker_info_reports_running_and_exited_jobs() {
    let mut server = Server::with_demo("info-cli");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let live = server.launch(&["sleep", "30"]);
    let exited = server.launch(&["true"]);
    server.call("POST", &format!("{exited}/wait"), 200);
    let format = "{{.ServerVersion}} {{.OSType}} {{.Images}} {{.Containers}} {{.ContainersRunning}} {{.ContainersPaused}} {{.ContainersStopped}}";
    let output = docker(&server, &["info", "--format", format]);
    assert_eq!(
        output.trim(),
        format!("{} linux 1 2 1 0 1", env!("CARGO_PKG_VERSION"))
    );
    let output = docker(&server, &["info"]);
    assert!(output.contains("Containers: 2"), "{output}");
    server.call("DELETE", &format!("{live}?force=1"), 204);
    server.shutdown();
}

//! A CI job publishes an artifact. Cleanup must leave both the artifact and
//! another project's completed job accessible on the same private daemon.
use super::{docker, docker_command, Server};
use std::process::Command;

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS, mount_setattr and Linux user namespaces"]
fn project_cleanup_preserves_shared_image_and_named_artifacts() {
    let mut server = Server::with_demo("docker-flow");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let cli = |args: &[&str]| docker(&server, args).trim().to_owned();
    let run = |args: &[&str]| {
        let mut command = vec!["run", "--network=none", "--pull=never"];
        command.extend_from_slice(args);
        cli(&command)
    };

    assert!(Command::new(env!("CARGO_BIN_EXE_bolt"))
        .env("BOLT_HOME", &server.base)
        .args(["tag", "demo", "ci:current"])
        .status()
        .unwrap()
        .success());
    let image = cli(&["image", "ls", "--format={{.Repository}}:{{.Tag}}", "ci"]);
    assert_eq!(image, "ci:current");
    let volume = cli(&["volume", "create", "--label=project=ci", "artifacts"]);
    assert_eq!(volume, "artifacts");

    run(&[
        "--name=builder",
        "--label=project=ci",
        "--volume=artifacts:/out",
        &image,
        "sh",
        "-ec",
        "echo built > /out/result",
    ]);
    run(&[
        "--name=independent",
        "--label=project=other",
        "demo",
        "echo",
        "preserved",
    ]);

    // Discover the aliased build through its original tag. Both containers
    // have the same image ID, so pruning by image would discard too much.
    assert_eq!(
        cli(&[
            "ps",
            "-a",
            "--filter=ancestor=demo",
            "--filter=network=none",
            "--filter=volume=artifacts",
            "--filter=exited=0",
            "--format={{.Names}}",
        ]),
        "builder"
    );
    cli(&["container", "prune", "--force", "--filter=label=project=ci"]);
    assert_eq!(cli(&["ps", "-a", "--format={{.Names}}"]), "independent");
    assert_eq!(cli(&["logs", "independent"]), "preserved");
    assert_eq!(
        cli(&[
            "volume",
            "ls",
            "-q",
            "--filter=label=project=ci",
            "--filter=dangling=true",
        ]),
        volume
    );
    assert_eq!(
        run(&[
            "--rm",
            "--volume=artifacts:/out:ro",
            &image,
            "cat",
            "/out/result",
        ]),
        "built"
    );
    server.shutdown();
}

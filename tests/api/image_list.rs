//! Exercise image discovery without requiring a registry or a child namespace.
use super::{block_pull, docker, docker_command, pending_pulls, Server};
use serde_json::json;
use std::{fs, os::unix::fs::symlink};

fn seed(server: &Server, tag: &str) -> String {
    let digest = "a".repeat(64);
    for dir in ["tags", "layers", "images"] {
        fs::create_dir_all(server.base.join(dir)).unwrap();
    }
    fs::create_dir_all(server.base.join("images").join(&digest)).unwrap();
    fs::write(server.base.join("layers").join(&digest), &digest).unwrap();
    fs::write(server.base.join("tags").join(tag), &digest).unwrap();
    digest
}

#[test]
fn published_tags_group_by_configured_id_and_never_start_pulls() {
    let mut server = Server::start("image-list");
    let _lock = block_pull(&server, "pending");
    let list = |q: &str| server.call("GET", &format!("/v1.44/images/json{q}"), 200);
    assert_eq!(list(""), json!([]));
    let digest = seed(&server, "local:demo");
    seed(&server, "alias:test");
    let root = server.base.join("images").join(&digest);
    fs::write(root.join("payload"), vec![1; 65536]).unwrap();
    let tags = server.base.join("tags");
    let job = server.create_body(&json!({
        "Image":"local:demo", "Cmd":["true"], "HostConfig":{"NetworkMode":"none"}
    }));
    let rows = list("?all=1&shared-size=false");
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["Id"], format!("sha256:{digest}"));
    assert_eq!(rows[0]["RepoTags"], json!(["alias:test", "local:demo"]));
    assert_eq!(rows[0]["Containers"], 1);
    assert_eq!(rows[0]["SharedSize"], -1);
    let size = rows[0]["Size"].as_u64().unwrap();
    assert!(size >= 65536);
    let cached = server.base.join("sizes").join(&digest);
    assert_eq!(fs::read_to_string(&cached).unwrap(), size.to_string());
    fs::remove_file(&cached).unwrap();
    // Two tags of the same image do not make its layers shared. A request
    // for shared sizes must also backfill legacy measurements.
    assert_eq!(list("?shared-size=1")[0]["SharedSize"], 0);
    assert_eq!(fs::read_to_string(&cached).unwrap(), size.to_string());
    assert_eq!(list("")[0]["Size"], size);
    let inspect = |name: &str| server.call("GET", &format!("/v1.44/images/{name}/json"), 200);
    assert_eq!(inspect("local:demo")["Size"], size);
    // Inspect by ID must backfill the same legacy layer even before a list.
    fs::remove_file(&cached).unwrap();
    let details = inspect(&digest[..12]);
    assert_eq!(details["Size"], size);
    assert_eq!(details["Id"], rows[0]["Id"]);
    assert_eq!(fs::read_to_string(&cached).unwrap(), size.to_string());
    assert_eq!(inspect("alias:test")["Size"], size);
    for field in ["Created", "Config"] {
        assert!(rows[0].get(field).is_none());
    }
    assert_eq!(
        list("?filters=%7B%22reference%22%3A%7B%22local%22%3Atrue%7D%7D")[0]["RepoTags"],
        json!(["local:demo"])
    );
    assert_eq!(
        list(r#"?filters={"reference":["unknown","*:test"],"dangling":["false"]}"#)[0]["RepoTags"],
        json!(["alias:test"])
    );
    assert_eq!(list(r#"?filters={"dangling":["true"]}"#), json!([]));
    assert_eq!(list(r#"?filters={"reference":["pending"]}"#), json!([]));
    assert_eq!(pending_pulls(&server), 0);

    // Same rootfs, different execution defaults. Existing jobs stay with
    // the immutable ID resolved at creation, even after replacing a tag.
    fs::write(
        tags.join("local:demo"),
        json!({
            "version":1, "rootfs":digest, "config":{
                "Entrypoint":[], "Cmd":["true"], "Env":["SECRET=private-value"],
                "WorkingDir":"", "User":""
            }
        })
        .to_string(),
    )
    .unwrap();
    let new_id = server.call("GET", "/images/local:demo/json", 200)["Id"].clone();
    let rows = list("");
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let changed = rows.iter().find(|r| r["Id"] == new_id).unwrap();
    assert_eq!(changed["Containers"], 0);
    assert_eq!(changed["RepoTags"], json!(["local:demo"]));
    assert!(!changed.to_string().contains("private-value"));
    // A different image using the same root still counts when filtered out.
    let shared = list(r#"?shared-size=true&filters={"reference":["alias:*"]}"#);
    assert_eq!(shared.as_array().unwrap().len(), 1);
    assert_eq!(shared[0]["SharedSize"], size);
    assert_eq!(shared[0]["Size"], size);
    let alias = list(r#"?filters={"reference":["alias:*"]}"#);
    assert_eq!(alias[0]["Containers"], 1);
    server.call("DELETE", &job, 204);
    assert_eq!(
        list(r#"?filters={"reference":["alias"]}"#)[0]["Containers"],
        0
    );
    server.shutdown();
}

#[test]
fn reject_unknown_filters_and_oversized_or_invalid_stores() {
    let mut server = Server::start("image-list-options");
    for query in [
        "all=1&all=0",
        "all=yes",
        "shared-size=invalid",
        "unknown=1",
        "filters=[]",
        r#"filters={"unknown":["unsupported"]}"#,
        r#"filters={"label":["=missing"]}"#,
        r#"filters={"label":{"tier":false}}"#,
        r#"filters={"label":["tier"],"label":["team"]}"#,
        r#"filters={"reference":["a[bc]"]}"#,
        r#"filters={"reference":[""]}"#,
        r#"filters={"reference":{"demo":false}}"#,
        r#"filters={"reference":["a"],"reference":["b"]}"#,
        r#"filters={"dangling":["yes"]}"#,
        r#"filters={"dangling":["true","false"]}"#,
    ] {
        server.call("GET", &format!("/images/json?{query}"), 400);
    }
    let digest = seed(&server, "demo");
    let tags = server.base.join("tags");
    symlink("demo", tags.join("bad")).unwrap();
    server.call("GET", "/images/json", 500);
    fs::remove_file(tags.join("bad")).unwrap();
    for i in 0..1024 {
        fs::write(tags.join(format!("alias-{i}")), &digest).unwrap();
    }
    server.call("GET", "/images/json", 500);
    server.call("GET", "/images/demo/json", 200);
    server.shutdown();
}

#[test]
fn metadata_limit_applies_to_selected_references_only() {
    let mut server = Server::start("image-list-cap");
    let digest = seed(&server, "demo");
    let data = json!({
        "version":1, "rootfs":digest, "config":{
            "Entrypoint":[], "Cmd":["true"], "Env":[format!("VALUE={}", "x".repeat(125 * 1024))],
            "WorkingDir":"", "User":""
        }
    })
    .to_string();
    for i in 0..67 {
        fs::write(server.base.join(format!("tags/app:{i}")), &data).unwrap();
    }
    let selected = server.call(
        "GET",
        r#"/images/json?filters={"reference":["app:1"]}"#,
        200,
    );
    assert_eq!(selected[0]["RepoTags"], json!(["app:1"]));
    server.call("GET", "/images/json", 500);
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI"]
fn docker_image_ls_formats_and_filters_local_tags() {
    let mut server = Server::start("image-list-cli");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let digest = seed(&server, "local:demo");
    seed(&server, "unrelated:other");
    let root = server.base.join("images").join(&digest);
    fs::write(root.join("payload"), vec![1; 65536]).unwrap();
    let size = docker(
        &server,
        &["image", "inspect", "--format", "{{.Size}}", "local:demo"],
    );
    assert!(size.trim().parse::<u64>().unwrap() >= 65536);
    let rows = server.call("GET", "/images/json", 200);
    assert_eq!(rows[0]["Size"].to_string(), size.trim());
    let output = docker(
        &server,
        &[
            "image",
            "ls",
            "--all",
            "--format",
            "{{.Repository}}:{{.Tag}}",
            "local",
        ],
    );
    assert_eq!(output.trim(), "local:demo");
    let ids = docker(
        &server,
        &[
            "images",
            "--quiet",
            "--no-trunc",
            "--filter",
            "reference=local:*",
        ],
    );
    assert_eq!(ids.trim(), format!("sha256:{digest}"));
    label_image(&server, &digest);
    let output = docker(
        &server,
        &[
            "image",
            "ls",
            "--filter",
            "label=tier=web",
            "--filter",
            "label=empty",
            "--format",
            "{{.Repository}}:{{.Tag}}",
        ],
    );
    assert_eq!(output.trim(), "tagged:v1");
    server.shutdown();
}

fn label_image(server: &Server, digest: &str) {
    let config = json!({
        "Entrypoint":[], "Cmd":["true"], "Env":["tier=other"], "WorkingDir":"", "User":"",
        "Metadata":{"Labels":{"tier":"web","empty":"","expression":"x=y"}}
    });
    let record = json!({"version":1,"rootfs":digest,"config":config});
    fs::write(server.base.join("tags/tagged:v1"), record.to_string()).unwrap();
}

#[test]
fn labels_filter_images_by_configuration_and_combine_with_tag_patterns() {
    let mut server = Server::start("image-list-label");
    let digest = seed(&server, "plain:v1");
    label_image(&server, &digest);
    let list = |filters: &str| server.call("GET", &format!("/images/json?filters={filters}"), 200);
    for filters in [
        r#"{"label":["tier","empty=","expression=x=y"]}"#,
        r#"{"label":{"tier=web":true},"reference":["tagged:*"]}"#,
    ] {
        let rows = list(filters);
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["RepoTags"], json!(["tagged:v1"]));
        assert_eq!(rows[0]["Labels"]["tier"], "web");
    }
    for filters in [
        r#"{"label":["tier=other"]}"#,
        r#"{"label":["tier="]}"#,
        r#"{"label":["tier","missing"]}"#,
        r#"{"label":["tier"],"reference":["plain:*"]}"#,
    ] {
        assert_eq!(list(filters), json!([]));
    }
    server.shutdown();
}

#[test]
fn tag_pins_execution_defaults_and_accepts_docker_repository_names() {
    let mut server = Server::start("image-tag");
    let digest = seed(&server, "app:v1");
    let tags = server.base.join("tags");
    let original = tags.join("app:v1");
    fs::write(
        &original,
        json!({
            "version":1, "rootfs":digest, "config":{
                "Entrypoint":["/bin/sh"],"Cmd":["-c","echo ok"],"Env":["MODE=original"],
                "WorkingDir":"/tmp","User":"0"
            }
        })
        .to_string(),
    )
    .unwrap();
    let inspect = |tag: &str| server.call("GET", &format!("/images/{tag}/json"), 200);
    let old = inspect("app:v1");
    server.call(
        "POST",
        "/v1.44/images/app%3Av1/tag?repo=docker.io%2Flibrary%2Fworker&tag=V1",
        201,
    );
    server.call(
        "POST",
        "/images/docker.io/library/worker:V1/tag?repo=release",
        201,
    );
    server.call("POST", "/images/release/tag?repo=copy&tag=_candidate", 201);
    fs::write(&original, &digest).unwrap();
    assert_ne!(inspect("app:v1")["Id"], old["Id"]);
    let id = old["Id"].as_str().unwrap();
    for (source, tag) in [(id, "full"), (&id[7..19], "short")] {
        server.call(
            "POST",
            &format!("/images/{source}/tag?repo=copy&tag={tag}"),
            201,
        );
    }
    for name in [
        "worker:V1",
        "release:latest",
        "copy:_candidate",
        "copy:full",
        "copy:short",
    ] {
        let alias = inspect(name);
        assert_eq!(alias["Id"], old["Id"]);
        assert_eq!(alias["Config"], old["Config"]);
        assert_eq!(alias["RootFS"], old["RootFS"]);
    }
    assert_eq!(inspect("release")["RepoTags"], json!(["release:latest"]));
    for key in [id, &id[7..19]] {
        assert_eq!(inspect(key)["Id"], old["Id"]);
        assert_eq!(
            inspect(key)["RepoTags"],
            json!([
                "copy:_candidate",
                "copy:full",
                "copy:short",
                "release:latest",
                "worker:V1"
            ])
        );
    }
    // A real repository name can look exactly like a different image's ID.
    // Bare lookup must agree with inspect even when only :latest exists.
    let hex_repo = &id[7..19];
    fs::write(tags.join(format!("{hex_repo}:latest")), &digest).unwrap();
    server.call("POST", &format!("/images/{hex_repo}/tag?repo=byname"), 201);
    assert_eq!(inspect("byname")["Id"], inspect("app:v1")["Id"]);
    assert_eq!(inspect("release")["Id"], old["Id"]);
    assert_eq!(fs::read_dir(server.base.join("images")).unwrap().count(), 1);
    // As in Docker, a tag moves to another image. Its other names stay.
    server.call("POST", "/images/app:v1/tag?repo=worker&tag=V1", 201);
    assert_eq!(inspect("worker:V1")["Id"], inspect("app:v1")["Id"]);
    assert_eq!(inspect("release")["Id"], old["Id"]);
    server.shutdown();
}

#[test]
fn tag_rejects_unsafe_inputs_and_never_waits_for_an_import() {
    let mut server = Server::start("image-tag-errors");
    let digest = seed(&server, "demo");
    let tags = server.base.join("tags");
    for query in [
        "",
        "repo=",
        "repo=app:wrong",
        "repo=Mixed",
        "repo=app..test",
        "repo=a%2F%2Fb",
        "repo=team%2FMixed",
        "repo=team%2Fapp%40sha256:aa",
        "repo=https:%2F%2Fexample.com%2Fapp",
        "repo=..",
        "repo=app&tag=.",
        "repo=app&tag=",
        "repo=app&tag=-v1",
        "repo=app&tag=x:y",
        "repo=app&tag=x%2Fy",
        "repo=app&repo=other",
        "repo=app&tag=v&tag=w",
        "repo=app&force=1",
        "repo=%zz",
    ] {
        server.call("POST", &format!("/images/demo/tag?{query}"), 400);
    }
    for source in [
        "../demo",
        "%2e%2e%2fdemo",
        "private%2F%2Fdemo",
        "private/Demo",
        "foo@sha256:bad",
    ] {
        server.call("POST", &format!("/images/{source}/tag?repo=invalid"), 400);
    }
    super::read_reply(
        server.request(
            "POST",
            "/images/demo/tag?repo=invalid",
            r#"{"repo":"other"}"#,
        ),
        400,
    );
    assert_eq!(fs::read_dir(&tags).unwrap().count(), 1);
    let lock = block_pull(&server, "busy:latest");
    server.call("POST", "/images/demo/tag?repo=busy", 503);
    assert_eq!(
        server.call("GET", "/version", 200)["Platform"]["Name"],
        "Bolt"
    );
    super::release_lock(lock);
    server.call("POST", "/images/demo/tag?repo=busy", 409);
    assert!(!tags.join("busy:latest").exists());
    let _held = block_pull(&server, "pending");
    seed(&server, "pending:latest");
    server.call("POST", "/images/pending/tag?repo=invalid", 404);
    assert_eq!(pending_pulls(&server), 0);
    server.call("POST", "/images/missing/tag?repo=invalid", 404);
    symlink("demo", tags.join("bad")).unwrap();
    server.call("POST", "/images/bad/tag?repo=invalid", 500);
    fs::remove_file(tags.join("bad")).unwrap();
    symlink("missing", tags.join("broken:latest")).unwrap();
    server.call("POST", "/images/demo/tag?repo=broken", 409);
    fs::remove_file(tags.join("broken:latest")).unwrap();

    let other = format!("{}b", &digest[..63]);
    fs::create_dir(server.base.join("images").join(&other)).unwrap();
    fs::write(tags.join("second"), &other).unwrap();
    server.call(
        "POST",
        &format!("/images/{}/tag?repo=invalid", &digest[..12]),
        409,
    );
    server.call("GET", &format!("/images/{}/json", &digest[..12]), 409);
    assert!(!tags.join("invalid:latest").exists());
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI and Linux user namespaces with BOLT_TEST_ROOTFS"]
fn docker_tag_shares_native_images_and_runs_implicit_latest() {
    let mut server = Server::with_demo("image-tag-cli");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    docker(&server, &["tag", "demo", "worker"]);
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_bolt"))
        .env("BOLT_HOME", &server.base)
        .args(["image", "inspect", "worker:latest"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let native: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        native["Id"],
        server.call("GET", "/images/demo/json", 200)["Id"]
    );
    assert_eq!(
        docker(
            &server,
            &[
                "run",
                "--rm",
                "--network=none",
                "--pull=never",
                "worker",
                "echo",
                "tagged"
            ]
        )
        .trim(),
        "tagged"
    );
    docker(&server, &["image", "tag", "worker:latest", "worker:v2"]);
    let id = native["Id"].as_str().unwrap();
    docker(&server, &["tag", &id[7..19], "worker:by-id"]);
    for key in [id, &id[7..19]] {
        assert_eq!(
            docker(&server, &["image", "inspect", "--format", "{{.Id}}", key]).trim(),
            id
        );
    }
    assert_eq!(
        server.call("GET", "/images/worker:by-id/json", 200)["Id"],
        id
    );
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI and Linux user namespaces with BOLT_TEST_ROOTFS"]
fn docker_run_by_image_id_preserves_identity_through_logs_and_removal() {
    let mut server = Server::with_demo("image-id-run");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    docker(&server, &["tag", "demo", "worker:stable"]);
    let image = server.call("GET", "/images/worker:stable/json", 200);
    let id = image["Id"].as_str().unwrap();
    let short = &id.strip_prefix("sha256:").unwrap()[..12];
    for key in [id, short] {
        let result = docker(
            &server,
            &[
                "run",
                "-d",
                "--network=none",
                "--pull=never",
                key,
                "echo",
                "done",
            ],
        );
        let job = result.trim();
        assert_eq!(job.len(), 64);
        assert_eq!(docker(&server, &["wait", job]).trim(), "0");
        let inspect = format!("/containers/{job}/json");
        assert_eq!(server.call("GET", &inspect, 200)["Image"], id);
        assert_eq!(
            docker(&server, &["inspect", "--format", "{{.Image}}", job]).trim(),
            id
        );
        // The alias must find a job launched without the alias in its config.
        assert_eq!(
            docker(
                &server,
                &[
                    "ps",
                    "-aq",
                    "--no-trunc",
                    "--filter",
                    "ancestor=worker:stable"
                ]
            )
            .trim(),
            job
        );
        let logs = docker(&server, &["logs", "--timestamps", job]);
        assert!(logs.ends_with("Z done\n"), "{logs:?}");
        docker(&server, &["rm", job]);
        server.call("GET", &inspect, 404);
    }
    assert_eq!(server.call("GET", "/info", 200)["Images"], 1);
    server.shutdown();
}

#[test]
fn full_names_resolve_in_every_docker_spelling() {
    let mut server = Server::start("image-full-names");
    let digest = seed(&server, "app:v1");
    let tag = |query: &str| server.call("POST", &format!("/images/app:v1/tag?{query}"), 201);
    tag("repo=localhost:5000%2Fteam%2Fapp&tag=v1");
    tag("repo=docker.io%2Fteam%2Fapp");
    // One file per name, never a directory named by a client.
    let tags = server.base.join("tags");
    assert!(tags.join("localhost:5000+team+app:v1").is_file());
    for (name, stored) in [
        ("localhost:5000/team/app:v1", "localhost:5000/team/app:v1"),
        (
            "localhost:5000%2Fteam%2Fapp%3Av1",
            "localhost:5000/team/app:v1",
        ),
        ("team/app", "team/app:latest"),
        ("docker.io/team/app:latest", "team/app:latest"),
        ("docker.io/library/app:v1", "app:v1"),
    ] {
        let details = server.call("GET", &format!("/v1.44/images/{name}/json"), 200);
        assert_eq!(details["Id"], format!("sha256:{digest}"));
        assert_eq!(details["RepoTags"], json!([stored]), "{name}");
    }
    let names = |pattern: &str| {
        let filters = json!({"reference":[pattern]});
        let rows = server.call("GET", &format!("/images/json?filters={filters}"), 200);
        rows[0]["RepoTags"].clone()
    };
    assert_eq!(names("*/team/*"), json!(["localhost:5000/team/app:v1"]));
    assert_eq!(names("docker.io/team/app"), json!(["team/app:latest"]));
    assert_eq!(names("app:v?"), json!(["app:v1"]));
    let job = server.create_body(&json!({
        "Image":"docker.io/team/app", "Cmd":["true"], "HostConfig":{"NetworkMode":"none"}
    }));
    let filters = json!({"ancestor":["localhost:5000/team/app:v1"]});
    let found = server.call(
        "GET",
        &format!("/containers/json?all=1&filters={filters}"),
        200,
    );
    assert_eq!(found[0]["Image"], "docker.io/team/app");
    server.call("DELETE", &job, 204);
    let absent = server.call("GET", "/images/localhost:5000/team/other/json", 404);
    assert_eq!(
        absent["message"],
        "No such image: localhost:5000/team/other"
    );
    server.shutdown();
}

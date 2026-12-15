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
    for field in ["Created", "Size", "Config"] {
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
        "shared-size=1",
        "unknown=1",
        "filters=[]",
        r#"filters={"label":["unsupported"]}"#,
        r#"filters={"reference":["a*b*"]}"#,
        r#"filters={"reference":["ab?"]}"#,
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
    for i in 0..256 {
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
    for i in 0..17 {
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
    server.shutdown();
}

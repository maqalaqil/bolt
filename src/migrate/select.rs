//! What to copy from another engine, and how to read a volume there. Nothing
//! here touches Bolt's store, so `bolt import` on a Mac (macos/import) uses
//! this file too.
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

const TARGET: &str = "/bolt-import";

/// The volumes to copy, sorted by name. Anonymous ones belong to a container
/// and are copied only when the user names them.
pub(crate) fn plan(listed: &Value, wanted: &[String]) -> Result<Vec<String>> {
    let local = |volume: &&Value| volume["Driver"] == "local";
    let mut names: Vec<String> = listed["Volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(local)
        .filter_map(|volume| volume["Name"].as_str().map(str::to_owned))
        .collect();
    if wanted.is_empty() {
        let generated =
            |name: &str| name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit());
        names.retain(|name| !generated(name));
    } else {
        for name in wanted {
            ensure!(
                names.contains(name),
                "the engine has no local volume {name}"
            );
        }
        names.retain(|name| wanted.contains(name));
    }
    names.sort_unstable();
    Ok(names)
}

/// A running program can change files while they are read, and a database
/// copied that way may not start. Name the first such container.
pub(crate) fn user(containers: &Value, volume: &str) -> Option<String> {
    let uses = |container: &&Value| {
        container["Mounts"]
            .as_array()
            .is_some_and(|mounts| mounts.iter().any(|mount| mount["Name"] == volume))
    };
    let container = containers.as_array()?.iter().find(uses)?;
    let name = container["Names"][0].as_str().unwrap_or("unknown");
    Some(name.trim_start_matches('/').to_owned())
}

/// A container that never runs and shows the volume read-only at TARGET.
pub(crate) fn helper(images: &Value, name: &str) -> Result<Value> {
    let image = images[0]["Id"]
        .as_str()
        .context("the engine needs at least one image to read a volume")?;
    Ok(json!({
        "Image": image,
        "Cmd": ["true"],
        "Labels": {"bolt.import": name},
        "HostConfig": {
            "NetworkMode": "none",
            "Mounts": [{"Type": "volume", "Source": name, "Target": TARGET, "ReadOnly": true}],
        },
    }))
}

/// The request that reads the files of the helper's volume as a tar archive.
pub(crate) fn archive_of(helper: &str) -> String {
    format!("/containers/{helper}/archive?path={TARGET}/.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_local_volumes_are_chosen() {
        let generated = "ab".repeat(32);
        let listed = json!({"Volumes": [
            {"Name": "web", "Driver": "local"},
            {"Name": "data", "Driver": "local"},
            {"Name": generated, "Driver": "local"},
            {"Name": "remote", "Driver": "other"}
        ]});
        assert_eq!(plan(&listed, &[]).unwrap(), ["data", "web"]);
        let wanted = [generated.clone()];
        assert_eq!(plan(&listed, &wanted).unwrap(), wanted);
        assert!(plan(&listed, &["remote".into()]).is_err());
        assert!(plan(&json!({"Volumes": null}), &[]).unwrap().is_empty());
    }

    #[test]
    fn running_containers_are_found_by_their_volume() {
        let list = json!([{"Names": ["/db"], "Mounts": [{"Type": "volume", "Name": "data"}]}]);
        assert_eq!(user(&list, "data").as_deref(), Some("db"));
        assert_eq!(user(&list, "web"), None);
    }

    #[test]
    fn the_helper_reads_the_volume_without_network_or_writes() {
        let body = helper(&json!([{"Id": "sha256:1"}]), "data").unwrap();
        assert_eq!(body["HostConfig"]["Mounts"][0]["ReadOnly"], true);
        assert_eq!(body["HostConfig"]["NetworkMode"], "none");
        assert!(helper(&json!([]), "data").is_err());
        assert_eq!(
            archive_of("abc"),
            "/containers/abc/archive?path=/bolt-import/."
        );
    }
}

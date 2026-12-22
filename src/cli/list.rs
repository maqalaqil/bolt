//! Read-only Docker API summaries for the CLI and Desktop. Never start a server.
use super::args::{Args, Opt};
use crate::client::Client;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

// The shared endpoint from windows/src/guest.rs. Never probe a second server.
const WSL: &str = "/mnt/wsl/bolt/docker.sock";

pub(super) fn endpoint<'a>(local: &'a Path, args: &Args) -> &'a Path {
    if args.has("--wsl") {
        Path::new(WSL)
    } else {
        local
    }
}

pub(super) fn check_id(id: &str) -> Result<()> {
    ensure!(
        id.len() == 64
            && id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
        "use a full 64-character API container ID from bolt container ls --all --json"
    );
    Ok(())
}

pub(super) fn execute(local: &Path, args: Vec<String>) -> Result<i32> {
    let args = Args::parse(
        args,
        "usage: bolt container ls [-a|--all] [--json] [--wsl]",
        &[
            Opt::flag("--all", Some("-a")),
            Opt::flag("--json", None),
            Opt::flag("--wsl", None),
        ],
    )?;
    args.names(0, 0)?;
    let socket = endpoint(local, &args);
    let mut client = Client::new(socket, Some(Duration::from_secs(5)));
    let rows = snapshot(args.has("--all"), |route| client.json("GET", route, None)).with_context(
        || {
            format!(
                "could not list Docker API containers at {}",
                socket.display()
            )
        },
    )?;
    if args.has("--json") {
        println!("{}", Value::Array(rows));
    } else {
        println!("ID\tNAME\tIMAGE\tSTATUS");
        for row in rows {
            let field = |key: &str| row[key].as_str().unwrap_or_default();
            println!(
                "{}\t{}\t{}\t{}",
                &field("id")[..12],
                field("name"),
                field("image"),
                field("status")
            );
        }
    }
    Ok(0)
}

pub(super) fn require_bolt(mut get: impl FnMut(&str) -> Result<Value>) -> Result<()> {
    let version = get("/v1.44/version")?;
    ensure!(
        version["Platform"]["Name"] == "Bolt" && version["BoltVersion"].is_string(),
        "expected a Bolt server"
    );
    Ok(())
}

fn snapshot(all: bool, mut get: impl FnMut(&str) -> Result<Value>) -> Result<Vec<Value>> {
    require_bolt(&mut get)?;
    let rows = get(if all {
        "/v1.44/containers/json?all=1"
    } else {
        "/v1.44/containers/json"
    })?;
    rows.as_array()
        .context("expected a container list")?
        .iter()
        .map(summary)
        .collect()
}

// Omit commands, mount sources and arbitrary labels even from the JSON sent
// to Desktop. Compose project and service are untrusted display hints only.
fn summary(row: &Value) -> Result<Value> {
    let text = |v: &Value| {
        v.as_str()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| (32..127).contains(&c)))
    };
    let id = row["Id"].as_str().context("missing container ID")?;
    check_id(id)?;
    ensure!(
        text(&row["Names"][0])
            && text(&row["Image"])
            && text(&row["Status"])
            && text(&row["State"]),
        "invalid container summary"
    );
    let hint = |key: &str| {
        row["Labels"][key]
            .as_str()
            .filter(|s| {
                s.len() <= 128
                    && s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
            })
            .unwrap_or_default()
    };
    let ports: Vec<_> = row["Ports"]
        .as_array()
        .context("expected a port list")?
        .iter()
        .map(|port| {
            json!({
                "address":port["IP"], "published":port["PublicPort"],
                "target":port["PrivatePort"], "protocol":port["Type"]
            })
        })
        .collect();
    Ok(json!({
        "id": id, "name": row["Names"][0].as_str().unwrap_or_default().trim_start_matches('/'),
        "image": row["Image"], "status":row["Status"], "state":row["State"], "ports":ports,
        "project": hint("com.docker.compose.project"), "service": hint("com.docker.compose.service"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_only_bolt_summaries_and_drops_sensitive_fields() {
        for all in [true, false] {
            let mut requests = Vec::new();
            let rows = snapshot(all, |route| {
                requests.push(route.to_owned());
                if route.ends_with("version") {
                    return Ok(json!({"Platform":{"Name":"Bolt"}, "BoltVersion":"0.3"}));
                }
                Ok(json!([{
                    "Id": "a".repeat(64), "Names":["/db"], "Image":"db:1", "State":"running",
                    "Status":"Up 1 seconds", "Command":"private", "Mounts":[{"Source":"/private"}],
                    "Labels":{"key":"private","com.docker.compose.project":"my-project","com.docker.compose.service":"db"},
                    "Ports":[{"PrivatePort":53,"Type":"udp","IP":"127.0.0.1","PublicPort":5300},
                        {"PrivatePort":80,"Type":"tcp"}]
                }]))
            }).unwrap();
            let target = if all {
                "/v1.44/containers/json?all=1"
            } else {
                "/v1.44/containers/json"
            };
            assert_eq!(requests, ["/v1.44/version", target]);
            assert_eq!(rows[0]["name"], "db");
            assert_eq!(rows[0]["project"], "my-project");
            assert_eq!(rows[0]["service"], "db");
            assert_eq!(rows[0]["ports"][0]["published"], 5300);
            assert!(rows[0]["ports"][1]["published"].is_null());
            assert!(!rows[0].to_string().contains("private"));
        }
    }

    #[test]
    fn rejects_non_bolt_endpoint_and_invalid_records() {
        assert!(snapshot(true, |route| {
            assert_eq!(route, "/v1.44/version");
            Ok(json!({"Platform":{"Name":"Other"}}))
        })
        .is_err());
        assert!(summary(&json!({"Id":"short"})).is_err());
        assert!(execute(
            Path::new("/unused"),
            vec!["--socket".into(), "/other".into()]
        )
        .is_err());
    }
}

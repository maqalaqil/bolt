//! Another engine that Bolt reads from. This type can read, and create and
//! remove a helper container. It has no call that starts a container or that
//! changes an image or a volume.
use crate::client::{Client, Reply};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    env,
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    time::Duration,
};

// An engine may prepare an image for minutes before it sends the first byte.
const TIMEOUT: Duration = Duration::from_secs(15 * 60);

pub(super) struct Source {
    client: Client,
    pub(super) name: String,
}

fn home(path: &str) -> Option<PathBuf> {
    env::var_os("HOME").map(|home| Path::new(&home).join(path))
}

fn runtime(path: &str) -> Option<PathBuf> {
    env::var_os("XDG_RUNTIME_DIR").map(|dir| Path::new(&dir).join(path))
}

/// The places where an engine keeps its socket, most specific first.
fn candidates(engine: &str) -> Result<Vec<PathBuf>> {
    let places = match engine {
        "docker" => vec![
            env::var("DOCKER_HOST")
                .ok()
                .and_then(|host| host.strip_prefix("unix://").map(PathBuf::from)),
            runtime("docker.sock"),
            home(".docker/run/docker.sock"),
            home(".docker/desktop/docker.sock"),
            Some("/var/run/docker.sock".into()),
        ],
        "orbstack" => vec![home(".orbstack/run/docker.sock")],
        "kiri" => vec![
            runtime("kiri/docker.sock"),
            home(".kiri/docker.sock"),
            Some("/run/kiri/docker.sock".into()),
        ],
        path => {
            let path = path.strip_prefix("unix://").unwrap_or(path);
            ensure!(
                path.starts_with('/'),
                "expected docker, orbstack, kiri or the path of a socket, found {engine:?}"
            );
            return Ok(vec![path.into()]);
        }
    };
    Ok(places.into_iter().flatten().collect())
}

impl Source {
    pub(super) fn open(engine: &str) -> Result<Self> {
        let places = candidates(engine)?;
        let is_socket = |path: &&PathBuf| path.metadata().is_ok_and(|m| m.file_type().is_socket());
        let Some(path) = places.iter().find(is_socket) else {
            let list: Vec<_> = places.iter().map(|p| p.display().to_string()).collect();
            bail!(
                "found no socket for {engine}. Start it or pass its path with --from. Looked at {}",
                list.join(", ")
            );
        };
        let mut source = Self {
            client: Client::new(path, Some(TIMEOUT)),
            name: engine.to_owned(),
        };
        let version = source.json("/version")?;
        ensure!(
            version["Platform"]["Name"] != "Bolt",
            "{} is a Bolt server, not another engine",
            path.display()
        );
        Ok(source)
    }

    pub(super) fn json(&mut self, target: &str) -> Result<Value> {
        self.client
            .json("GET", target, None)
            .with_context(|| format!("reading {target} from {}", self.name))
    }

    /// Create a container without starting it and return its ID.
    pub(super) fn create(&mut self, body: &Value) -> Result<String> {
        let reply = self
            .client
            .json("POST", "/containers/create", Some(body))
            .context("creating a helper container")?;
        let id = reply["Id"].as_str().context("the engine sent no ID")?;
        ensure!(
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "the engine sent an invalid ID"
        );
        Ok(id.to_owned())
    }

    /// Remove a container that `create` returned.
    pub(super) fn remove(&mut self, id: &str) -> Result<()> {
        let target = format!("/containers/{id}");
        self.client.json("DELETE", &target, None).map(drop)
    }

    /// Read a reply as a stream.
    pub(super) fn stream(&mut self, target: &str) -> Result<Reply<'_>> {
        self.client.send("GET", target, None)?.success()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engines_are_names_or_socket_paths() {
        assert_eq!(
            candidates("unix:///tmp/x.sock").unwrap(),
            [PathBuf::from("/tmp/x.sock")]
        );
        assert_eq!(
            candidates("/tmp/x.sock").unwrap(),
            [PathBuf::from("/tmp/x.sock")]
        );
        assert!(candidates("docker")
            .unwrap()
            .contains(&"/var/run/docker.sock".into()));
        for bad in ["", "podman", "tcp://localhost:2375", "x.sock"] {
            assert!(candidates(bad).is_err(), "{bad}");
        }
    }
}

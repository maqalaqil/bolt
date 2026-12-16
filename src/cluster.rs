//! `bolt k8s`: one k3s node in a privileged background service. The cluster
//! lives in volumes, so it survives a stop. Everything here goes through the
//! same commands that a user could type.
use crate::{
    cli::args::{Args, Opt},
    mounts,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    ffi::OsString,
    io::Write,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const USAGE: &str = "usage: bolt k8s start [--port PORT] [--image IMAGE] [--timeout SECONDS] | \
                     status [--json] | kubectl [args...] | kubeconfig | stop | delete --force";
const NAME: &str = "bolt-k8s";
const IMAGE: &str = "docker.io/rancher/k3s:v1.37.3-k3s1";
const API_PORT: &str = "6443";
const VOLUMES: [(&str, &str); 3] = [
    ("bolt-k8s-data", "/var/lib/rancher"),
    ("bolt-k8s-kubelet", "/var/lib/kubelet"),
    ("bolt-k8s-config", "/etc/rancher"),
];
const NODE: &str = include_str!("cluster/node.sh");
const KUBECONFIG: &str = "/etc/rancher/k3s/k3s.yaml";
const READY: [&str; 4] = ["kubectl", "wait", "--for=condition=Ready", "node/bolt"];
// A node runs many small processes. This bounds a runaway pod all the same.
const TASKS: &str = "16384";

struct Cluster<'a> {
    store: &'a Path,
}

impl Cluster<'_> {
    fn bolt(&self, args: &[&str]) -> Result<Command> {
        let mut command = Command::new("/proc/self/exe");
        command.args(args).env("BOLT_HOME", self.store);
        Ok(command)
    }

    fn output(&self, args: &[&str]) -> Result<Output> {
        Ok(self.bolt(args)?.stdin(Stdio::null()).output()?)
    }

    fn checked(&self, args: &[&str]) -> Result<String> {
        let out = self.output(args)?;
        if !out.status.success() {
            let text = String::from_utf8_lossy(&out.stderr);
            bail!("{}", text.trim().trim_start_matches("bolt: "));
        }
        Ok(String::from_utf8(out.stdout)?)
    }

    fn running(&self) -> Result<bool> {
        let list: Value = serde_json::from_str(&self.checked(&["ps", "--json"])?)?;
        let jobs = list.as_array().context("unexpected job list")?;
        Ok(jobs.iter().any(|job| job["name"] == NAME))
    }

    fn port(&self) -> Result<u16> {
        let address = self.checked(&["port", NAME, API_PORT])?;
        let port = address.trim().rsplit(':').next().unwrap_or_default();
        port.parse().context("unexpected published port")
    }

    fn start(&self, args: &Args) -> Result<()> {
        ensure!(
            !self.running()?,
            "the cluster is running already. See bolt k8s status"
        );
        let seconds = args.get("--timeout").unwrap_or("180");
        let timeout: u64 = seconds.parse().context("--timeout needs whole seconds")?;
        let port: u16 = args
            .get("--port")
            .unwrap_or(API_PORT)
            .parse()
            .context("--port needs a port number")?;
        let publish = format!("{port}:{API_PORT}");
        let mounts: Vec<_> = VOLUMES
            .iter()
            .map(|(volume, target)| format!("{volume}:{target}"))
            .collect();
        let mut run = vec!["run", "-d", "--name", NAME, "--hostname", "bolt"];
        run.extend(["--privileged", "--pids-limit", TASKS, "--network", "slirp"]);
        run.extend(["-p", &publish]);
        for (mount, (volume, _)) in mounts.iter().zip(VOLUMES) {
            if !mounts::volume_names(self.store, usize::MAX)?.contains(&volume.to_owned()) {
                self.checked(&["volume", "create", volume])?;
            }
            run.extend(["-v", mount]);
        }
        run.extend(["--entrypoint", "/bin/sh"]);
        run.extend([args.get("--image").unwrap_or(IMAGE), "-c", NODE]);
        // The image can take a while, so its progress goes to the terminal.
        let status = self.bolt(&run)?.stdout(Stdio::null()).status()?;
        ensure!(status.success(), "the node did not start");
        self.wait(Duration::from_secs(timeout))
    }

    fn wait(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        let mut command = vec!["exec", NAME];
        command.extend(READY);
        command.push("--timeout=2s");
        loop {
            if self.output(&command)?.status.success() {
                return Ok(());
            }
            let reason = if !self.running()? {
                "the node stopped"
            } else if Instant::now() >= deadline {
                "the node is not ready yet"
            } else {
                thread::sleep(Duration::from_millis(100));
                continue;
            };
            bail!("{reason}. Read its output with: bolt logs --tail 50 {NAME}");
        }
    }

    /// The administrator's access file, with the address that works outside.
    fn kubeconfig(&self) -> Result<String> {
        let text = self
            .checked(&["exec", NAME, "cat", KUBECONFIG])
            .context("the cluster is not running")?;
        rewrite(&text, self.port()?)
    }

    fn status(&self, json: bool) -> Result<i32> {
        let running = self.running()?;
        let mut command = vec!["exec", NAME];
        command.extend(READY);
        command.push("--timeout=1s");
        let ready = running && self.output(&command)?.status.success();
        let port = if running { Some(self.port()?) } else { None };
        if json {
            let state = serde_json::json!({"running": running, "ready": ready, "port": port});
            println!("{state}");
        } else {
            match port {
                Some(port) if ready => println!("ready at https://127.0.0.1:{port}"),
                Some(_) => println!("running, not ready yet"),
                None => println!("stopped"),
            }
        }
        Ok(i32::from(!ready))
    }

    fn delete(&self) -> Result<()> {
        if self.running()? {
            self.checked(&["stop", NAME])?;
        }
        for (volume, _) in VOLUMES {
            if mounts::volume_names(self.store, usize::MAX)?.contains(&volume.to_owned()) {
                self.checked(&["volume", "rm", volume])?;
            }
        }
        Ok(())
    }
}

/// Rename k3s's generic entry and point it at the published port.
fn rewrite(text: &str, port: u16) -> Result<String> {
    let server = "server: https://127.0.0.1:6443";
    ensure!(text.contains(server), "unexpected kubeconfig from k3s");
    let mut out = String::new();
    for line in text.lines() {
        let trimmed = line.trim_start_matches([' ', '-']);
        let start = &line[..line.len() - trimmed.len()];
        let line = match trimmed.split_once(": ") {
            _ if trimmed == server => format!("{start}server: https://127.0.0.1:{port}"),
            Some((key @ ("name" | "cluster" | "user" | "current-context"), "default")) => {
                format!("{start}{key}: bolt")
            }
            _ => line.to_owned(),
        };
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

pub fn execute(store: &Path, args: Vec<OsString>) -> Result<i32> {
    let mut args = args.into_iter();
    let command = args.next().and_then(|arg| arg.into_string().ok());
    let cluster = Cluster { store };
    if command.as_deref() == Some("kubectl") {
        let mut kubectl = cluster.bolt(&["exec", "-i", NAME, "kubectl"])?;
        return Err(kubectl.args(args).exec()).context("running kubectl");
    }
    let rest = args
        .map(|arg| arg.into_string())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| anyhow::anyhow!("arguments must be UTF-8"))?;
    let parse = |known: &[Opt]| -> Result<Args> {
        let args = Args::parse(rest.clone(), USAGE, known)?;
        args.names(0, 0)?;
        Ok(args)
    };
    match command.as_deref() {
        Some("start") => {
            cluster.start(&parse(&[
                Opt::value("--port", None),
                Opt::value("--image", None),
                Opt::value("--timeout", None),
            ])?)?;
            println!("The cluster is ready. Try: bolt k8s kubectl get nodes");
        }
        Some("status") => {
            let args = parse(&[Opt::flag("--json", None)])?;
            return cluster.status(args.has("--json"));
        }
        Some("kubeconfig") => {
            parse(&[])?;
            std::io::stdout().write_all(cluster.kubeconfig()?.as_bytes())?;
        }
        Some("stop") => {
            parse(&[])?;
            cluster.checked(&["stop", NAME])?;
        }
        Some("delete") => {
            let args = parse(&[Opt::flag("--force", Some("-f"))])?;
            ensure!(
                args.has("--force"),
                "this deletes the cluster and all data in it. Repeat with --force"
            );
            cluster.delete()?;
        }
        _ => bail!(USAGE),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kubeconfig_names_the_cluster_and_its_published_port() {
        let text = "apiVersion: v1\nclusters:\n- cluster:\n    \
                    certificate-authority-data: ZGVmYXVsdA==\n    \
                    server: https://127.0.0.1:6443\n  name: default\ncontexts:\n- context:\n    \
                    cluster: default\n    user: default\n  name: default\n\
                    current-context: default\nusers:\n- name: default\n  user:\n    \
                    client-key-data: a2V5\n";
        let out = rewrite(text, 28443).unwrap();
        assert!(out.contains("    server: https://127.0.0.1:28443\n  name: bolt\n"));
        assert!(out.contains("    cluster: bolt\n    user: bolt\n  name: bolt\n"));
        assert!(out.contains("current-context: bolt\nusers:\n- name: bolt\n  user:\n"));
        assert!(out.contains("ZGVmYXVsdA==") && !out.contains("default"));
        assert!(rewrite("apiVersion: v1", 1).is_err());
    }
}

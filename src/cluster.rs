//! `bolt k8s`: one k3s node in a privileged background service. The cluster
//! lives in volumes, so it survives a stop. Everything here goes through the
//! same commands that a user could type.
mod balancer;
mod doors;
mod images;
mod kubeconfig;
mod services;
mod settings;
use crate::{
    cli::args::{Args, Opt},
    mounts,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use settings::Settings;
use std::{
    ffi::OsString,
    fs,
    io::{self, IsTerminal, Write},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const USAGE: &str =
    "usage: bolt k8s start [--use] [--port PORT] [--version VERSION | --image IMAGE] \
                     [--tls-san NAME]... [--k3s-arg ARG]... [--defaults] [--timeout SECONDS] | \
                     status [--json] | load IMAGE... | kubectl [args...] | kubeconfig | stop | delete --force";
const NAME: &str = "bolt-k8s";
const IMAGE: &str = "docker.io/rancher/k3s:v1.37.3-k3s1";
const API_PORT: u16 = 6443;
/// Exactly the folders that the k3s image declares as volumes, so that none
/// of them becomes a new empty volume at each start. CNI addresses start fresh.
const VOLUMES: [(&str, &str); 4] = [
    ("bolt-k8s-data", "/var/lib/rancher/k3s"),
    ("bolt-k8s-kubelet", "/var/lib/kubelet"),
    ("bolt-k8s-config", "/etc/rancher"),
    ("bolt-k8s-logs", "/var/log"),
];
const MEMORY: &str = "/var/lib/cni";
const NODE: &str = include_str!("cluster/node.sh");
/// Why the node gave up, in the volume for /etc/rancher.
const FAILURE: &str = "bolt-failure";
const KUBECONFIG: &str = "/etc/rancher/k3s/k3s.yaml";
const READY: [&str; 4] = ["kubectl", "wait", "--for=condition=Ready", "node/bolt"];
/// Asks the kubelet itself, through the API server.
const HEALTH: [&str; 4] = [
    "kubectl",
    "get",
    "--raw",
    "/api/v1/nodes/bolt/proxy/healthz",
];
/// The kubelet's health page on its own port, without authentication.
const LIVE: &str = "http://127.0.0.1:10248/healthz";
const STOPPED: &str = "the cluster is not running. Start it with: bolt k8s start";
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
        let address = self.checked(&["port", NAME, &API_PORT.to_string()])?;
        let port = address.trim().rsplit(':').next().unwrap_or_default();
        port.parse().context("unexpected published port")
    }

    fn volumes(&self) -> Result<Vec<&'static str>> {
        let found = mounts::volume_names(self.store, usize::MAX)?;
        let names = VOLUMES.iter().map(|(name, _)| *name);
        Ok(names
            .filter(|name| found.iter().any(|found| found == name))
            .collect())
    }

    fn start(&self, args: &Args) -> Result<()> {
        ensure!(
            !self.running()?,
            "the cluster is running already. Stop it first to change its options"
        );
        let seconds = args.get("--timeout").unwrap_or("180");
        let timeout = seconds.parse().context("--timeout needs whole seconds")?;
        let mut settings = Settings::load(self.store)?;
        settings.change(args)?;
        let found = self.volumes()?;
        for (volume, _) in VOLUMES {
            if !found.contains(&volume) {
                self.checked(&["volume", "create", volume])?;
            }
        }
        let failure = self.store.join("volumes").join(VOLUMES[2].0).join(FAILURE);
        match fs::remove_file(&failure) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => (),
        }
        let started = self.launch(&settings, Duration::from_secs(timeout));
        if self.running()? {
            // It also keeps these if it only needs more time.
            settings.save(self.store)?;
        } else if let Ok(reason) = fs::read_to_string(&failure) {
            bail!("{}", reason.trim());
        }
        let access = kubeconfig::rewrite(&started?, settings.port)?;
        // The cluster works without this, for example through `k8s kubectl`.
        if let Err(error) = kubeconfig::install(&access, args.has("--use")) {
            eprintln!("bolt: warning: {error:#}");
        }
        if let Err(error) = self.start_balancer() {
            eprintln!("bolt: warning: LoadBalancer services get no port: {error:#}");
        }
        Ok(())
    }

    fn launch(&self, settings: &Settings, timeout: Duration) -> Result<String> {
        let publish = format!("127.0.0.1:{}:{API_PORT}", settings.port);
        let mut run = vec!["run", "-d", "--name", NAME, "--hostname", "bolt"];
        run.extend(["--privileged", "--pids-limit", TASKS, "--network", "slirp"]);
        run.extend(["-p", &publish]);
        let mounts = VOLUMES.map(|(volume, target)| format!("{volume}:{target}"));
        for mount in &mounts {
            run.extend(["-v", mount]);
        }
        run.extend(["--tmpfs", MEMORY]);
        run.extend(["--entrypoint", "/bin/sh"]);
        run.extend([&settings.image, "-c", NODE, "node"]);
        for name in &settings.names {
            run.extend(["--tls-san", name]);
        }
        run.extend(settings.k3s.iter().map(String::as_str));
        // The image can take a while, so its progress goes to the terminal.
        let status = self.bolt(&run)?.stdout(Stdio::null()).status()?;
        ensure!(status.success(), "the node did not start");
        self.wait(timeout)
    }

    /// After a restart the API still has the state from before the stop, so a
    /// ready node counts only once its kubelet answers. The node itself asks
    /// until then or for `seconds` and then prints its access file. It asks
    /// the kubelet's own port first, because that costs almost nothing while
    /// k3s starts, and then both questions through the API at once.
    fn ready(&self, seconds: u64) -> Result<Option<String>> {
        let script = format!(
            "end=$(($(date +%s) + {seconds}))\n\
             late() {{ [ $(date +%s) -ge $end ]; }}\n\
             until wget -q -T 1 -O /dev/null {LIVE}; do late && exit 1; sleep 0.02; done\n\
             until {} >/dev/null 2>&1 & h=$!\n\
             {} --timeout=2s >/dev/null 2>&1 && wait $h; do\n\
             wait $h; late && exit 1; sleep 0.05\n\
             done\n\
             exec cat {KUBECONFIG}",
            HEALTH.join(" "),
            READY.join(" "),
        );
        let out = self.output(&["exec", NAME, "sh", "-c", &script])?;
        Ok(out
            .status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned()))
    }

    /// Returns the node's access file.
    fn wait(&self, timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        // The output ends with the node, so keep the last of it.
        let mut last = String::new();
        loop {
            if let Some(access) = self.ready(5)? {
                return Ok(access);
            }
            if !self.running()? {
                bail!("the node stopped. Its last output was:\n{}", last.trim());
            }
            ensure!(
                Instant::now() < deadline,
                "the node is not ready yet. Read its output with: bolt logs --tail 50 {NAME}"
            );
            let logs = self.output(&["logs", "--tail", "10", NAME])?;
            if logs.status.success() {
                last = String::from_utf8_lossy(&[logs.stdout, logs.stderr].concat()).into_owned();
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// The administrator's access file, with the address that works outside.
    fn kubeconfig(&self) -> Result<String> {
        let text = self
            .checked(&["exec", NAME, "cat", KUBECONFIG])
            .context(STOPPED)?;
        kubeconfig::rewrite(&text, self.port()?)
    }

    fn status(&self, json: bool) -> Result<i32> {
        let running = self.running()?;
        let ready = running && self.ready(0)?.is_some();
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
            if running {
                for problem in balancer::problems(self)? {
                    println!("{problem}");
                }
            }
        }
        Ok(i32::from(!ready))
    }

    fn delete(&self) -> Result<()> {
        if self.running()? {
            // Its data goes, so the node need not stop in order.
            self.checked(&["stop", "-t", "0", NAME])?;
        }
        // The names are free at once. The files go in the background, as the
        // server deletes them. A running `bolt serve` retries what remains.
        let mut files = Vec::new();
        for volume in self.volumes()? {
            if let mounts::Removed::Files(item) = mounts::remove_volume(self.store, volume)? {
                files.push(item);
            }
        }
        if !files.is_empty() {
            let mut purge = self.bolt(&["__purge-volumes"])?;
            purge
                .args(&files)
                .stdin(Stdio::null())
                .stdout(Stdio::null());
            // It outlives this command on purpose, so nobody waits for it.
            #[allow(clippy::zombie_processes)]
            purge.stderr(Stdio::null()).spawn()?;
        }
        Settings::forget(self.store)?;
        kubeconfig::uninstall()
    }
}

pub fn execute(store: &Path, args: Vec<OsString>) -> Result<i32> {
    let mut args = args.into_iter();
    let command = args.next().and_then(|arg| arg.into_string().ok());
    let cluster = Cluster { store };
    if command.as_deref() == Some("kubectl") {
        ensure!(cluster.running()?, STOPPED);
        let terminal = io::stdin().is_terminal() && io::stdout().is_terminal();
        let flags = if terminal { "-it" } else { "-i" };
        let mut kubectl = cluster.bolt(&["exec", flags, NAME, "kubectl"])?;
        return Err(kubectl.args(args).exec()).context("running kubectl");
    }
    if command.as_deref() == Some(images::LAYER) {
        let digest = args.next().and_then(|arg| arg.into_string().ok());
        return images::layer(store, &digest.context(USAGE)?);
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
            let mut known = vec![Opt::flag("--use", None), Opt::value("--timeout", None)];
            known.extend(Settings::options());
            cluster.start(&parse(&known)?)?;
            println!("The cluster is ready. Try: bolt k8s kubectl get nodes");
        }
        Some("status") => {
            let args = parse(&[Opt::flag("--json", None)])?;
            return cluster.status(args.has("--json"));
        }
        Some("kubeconfig") => {
            parse(&[])?;
            io::stdout().write_all(cluster.kubeconfig()?.as_bytes())?;
        }
        Some("load") => {
            let args = Args::parse(rest.clone(), USAGE, &[])?;
            cluster.load(args.names(1, usize::MAX)?)?;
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
        Some(balancer::BALANCE) => cluster.balance_here()?,
        _ => bail!(USAGE),
    }
    Ok(0)
}

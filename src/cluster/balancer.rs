//! Keeps the ports of this machine in step with the services of the cluster.
//! It runs next to the node and ends with it.
use super::{
    doors::Doors,
    services::{Ports, Services, Update},
    Cluster, NAME,
};
use crate::runtime::identity;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::PathBuf,
    process::{Child, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::Duration,
};

const LIST: [&str; 5] = [
    "kubectl",
    "get",
    "services",
    "--all-namespaces",
    "--output=json",
];
const WATCH: [&str; 2] = ["--watch", "--output-watch-events"];
/// Another program can free a port at any time, and nothing reports it.
const RETRY: Duration = Duration::from_secs(5);
const FIRST: Duration = Duration::from_secs(20);
/// The hidden command that runs the balancer next to the node.
pub(super) const BALANCE: &str = "__balance";

/// Ends the watch with its reader.
struct Watch {
    child: Child,
    events: Receiver<Value>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Where `bolt k8s status` finds ports that could not open.
pub(super) fn problems_file(cluster: &Cluster) -> PathBuf {
    cluster.store.join("k8s-ports.json")
}

/// Lines for the user about ports that could not open.
pub(super) fn problems(cluster: &Cluster) -> Result<Vec<String>> {
    match fs::read(problems_file(cluster)) {
        Ok(text) => serde_json::from_slice(&text).context("reading the state of services"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

impl Cluster<'_> {
    fn watch(&self) -> Result<Watch> {
        let command = [&["exec", NAME], &LIST[..], &WATCH[..]].concat();
        let mut child = self
            .bolt(&command)?
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let output = child.stdout.take().context("no output")?;
        let (sender, events) = mpsc::channel();
        thread::spawn(move || {
            let events = serde_json::Deserializer::from_reader(io::BufReader::new(output));
            for event in events.into_iter::<Value>().map_while(Result::ok) {
                if sender.send(event).is_err() {
                    break;
                }
            }
        });
        Ok(Watch { child, events })
    }

    /// Report the state of services to their owners in the cluster.
    fn publish(&self, updates: Vec<Update>) {
        for (key, status) in updates {
            let Some((namespace, name)) = key.split_once('/') else {
                continue;
            };
            let patch = json!({ "status": status }).to_string();
            let result = self.checked(&[
                "exec",
                NAME,
                "kubectl",
                "patch",
                "service",
                name,
                "--namespace",
                namespace,
                "--subresource=status",
                "--type=merge",
                "--patch",
                &patch,
            ]);
            // The service can be gone by now. Then its next event follows.
            if let Err(error) = result {
                eprintln!("bolt: status of service {key}: {error:#}");
            }
        }
    }

    fn note(&self, services: &Services<impl Ports>, noted: &mut Vec<String>) -> Result<()> {
        let problems: Vec<_> = services
            .problems()
            .map(|(service, port, reason)| format!("service {service}, port {port}: {reason}"))
            .collect();
        if problems != *noted {
            let file = problems_file(self);
            let draft = file.with_extension("new");
            fs::write(&draft, serde_json::to_vec(&problems)?)?;
            fs::rename(draft, file)?;
            *noted = problems;
        }
        Ok(())
    }

    /// Follow the services until the connection to the cluster ends.
    fn follow(&self, services: &mut Services<impl Ports>, noted: &mut Vec<String>) -> Result<()> {
        let watch = self.watch()?;
        // Every cluster has a service. Once it arrives the watch sees all
        // later changes, so the list cannot hide one.
        let first = watch.events.recv_timeout(FIRST).context("no services")?;
        let list = self.checked(&[&["exec", NAME], &LIST[..]].concat())?;
        self.publish(services.list(&serde_json::from_str(&list)?));
        self.publish(services.event(&first).into_iter().collect());
        loop {
            self.note(services, noted)?;
            let event = if noted.is_empty() {
                let event = watch.events.recv();
                event.map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                watch.events.recv_timeout(RETRY)
            };
            match event {
                Ok(event) => self.publish(services.event(&event).into_iter().collect()),
                Err(RecvTimeoutError::Timeout) => self.publish(services.retry()),
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
        }
    }

    /// The node's first process, while the node runs.
    fn node(&self) -> Result<Option<u32>> {
        let list: Value = serde_json::from_str(&self.checked(&["ps", "--json"])?)?;
        let jobs = list.as_array().context("unexpected job list")?;
        let node = jobs.iter().find(|job| job["name"] == NAME);
        let pid = node.filter(|job| job["status"] == "running");
        let pid = pid.and_then(|job| job["pid"].as_u64());
        Ok(pid.and_then(|pid| u32::try_from(pid).ok()))
    }

    /// Start the balancer in the background. It ends with the node.
    pub(super) fn start_balancer(&self) -> Result<()> {
        let log = self.store.join("k8s-balancer.log");
        let log = File::create(&log).with_context(|| format!("creating {}", log.display()))?;
        let mut command = if identity::mapped() {
            let program = std::env::current_exe()?;
            let program = program.to_str().context("the path of bolt is not UTF-8")?;
            self.bolt(&["unshare", program, "k8s", BALANCE])?
        } else {
            self.bolt(&["k8s", BALANCE])?
        };
        command
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .process_group(0);
        // It outlives this command on purpose, so nobody waits for it.
        #[allow(clippy::zombie_processes)]
        command.spawn().context("starting the load balancer")?;
        Ok(())
    }

    /// Serve the node that runs now, until it stops. A balancer of an earlier
    /// node ends first, because the lock is held until then.
    pub(super) fn balance_here(&self) -> Result<()> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.store.join("k8s-balancer.lock"))?;
        // SAFETY: a valid descriptor; the lock ends with the process.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error()).context("locking the load balancer");
        }
        let Some(pid) = self.node()? else {
            return Ok(());
        };
        let doors = Doors::new(pid)?;
        // The number could belong to another process if the node just ended.
        ensure!(self.node()? == Some(pid), "the node stopped");
        self.balance(pid, doors)
    }

    /// Serve until the node with this first process stops.
    fn balance(&self, pid: u32, ports: impl Ports) -> Result<()> {
        let mut services = Services::new(ports);
        let mut noted = Vec::new();
        let mut failures = 0;
        while self.node()? == Some(pid) {
            match self.follow(&mut services, &mut noted) {
                Ok(()) => failures = 0,
                Err(error) => {
                    failures += 1;
                    ensure!(failures < 60, "{error:#}");
                }
            }
            thread::sleep(Duration::from_secs(1));
        }
        let _ = fs::remove_file(problems_file(self));
        Ok(())
    }
}

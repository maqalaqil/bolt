//! Small Unix-only Docker lifecycle API for trusted, local batch clients.
//! One nonblocking HTTP/1.1 loop owns all child processes, terminal I/O,
//! local port reservations and the in-memory container table.
mod bridges;
pub(crate) mod build;
pub(crate) mod cleanup;
mod create;
mod docker;
mod events;
mod exec;
mod files;
mod filters;
pub(crate) mod grpc;
pub(crate) mod health;
mod images;
mod import;
mod info;
mod inherit;
pub(crate) mod labels;
pub(crate) mod logconfig;
pub(crate) mod logs;
pub(crate) mod monitor;
pub(crate) use monitor::timestamp;
mod connect;
mod mounts;
mod networks;
mod policy;
mod ports;
mod prune;
mod purge;
pub(crate) mod reclaim;
mod records;
pub(crate) mod refusal;
mod resolver;
mod resources;
mod restart;
mod retirement;
mod saving;
mod shutdown;
pub(crate) mod signals;
mod standby;
mod stats;
mod stdio;
mod top;
pub(crate) mod transfer;
mod volumes;
pub(crate) mod writer;
use crate::{
    image::Resolved,
    job_from, registry,
    runtime::{self, reaper},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
pub(crate) use signals::signal as signal_number;
use std::{
    borrow::Cow,
    cell::Cell,
    collections::HashMap,
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    os::fd::{AsRawFd, OwnedFd},
    os::unix::{
        fs::MetadataExt,
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::Path,
    process::{Child, Command, Stdio},
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Default)]
struct CreateOptions {
    restart: policy::Rule,
    log: logconfig::Config,
    attach: [bool; 2],
    labels: labels::Labels,
    stdio: stdio::Config,
    stop: signals::Config,
    auto_remove: bool,
    mounts: Option<Box<mounts::Info>>,
    health: Option<Box<health::Config>>,
    ports: Option<Box<ports::Config>>,
    /// Ports that the image names, such as `53/udp`.
    exposed: Box<[String]>,
}

struct Container {
    events: events::Publisher,
    // Only containers that stay after they exit have a record on disk.
    record: Option<records::Entry>,
    sequence: u64,
    custom_name: Option<Box<str>>,
    options: CreateOptions,
    removed: Option<Exit>,
    tag: String,
    created: SystemTime,
    started: Option<SystemTime>,
    finished: Option<SystemTime>,
    logs: logs::Logs,
    image_id: String,
    image: crate::image::Root,
    job: runtime::Job,
    // Drop order matters. A probe has to be reaped before PID 1 can be.
    health: Option<Box<health::Health>>,
    child: Option<runtime::Child>,
    pidfd: Option<OwnedFd>,
    mount_pin: Option<cleanup::Pin>,
    ports: Option<Box<ports::Active>>,
    exit: Exit,
    startup: Option<crate::supervisor::Startup>,
    ready: bool,
    watch: ChildWatch,
    stopping: Option<signals::Stop>,
    paused: bool,
    pausing: Option<resources::Pausing>,
    /// Declared after the child, whose processes must leave it first.
    adoption: Option<crate::limits::Adoption>,
    /// What a container that moved had used when it got its first limit.
    unlimited: Option<Rc<stats::Before>>,
    retry: policy::Retry,
}

// Built afresh before poll and consumed before dispatching any new requests.
// A log or startup event must not trigger waitpid on every running job.
#[derive(Default)]
struct ChildWatch {
    startup: Option<usize>,
    pidfd: Option<usize>,
}

impl ChildWatch {
    fn register(
        fds: &mut Vec<libc::pollfd>,
        startup: Option<&crate::supervisor::Startup>,
        pidfd: Option<&OwnedFd>,
        timeout: &mut i32,
        fallback_ms: i32,
    ) -> Self {
        let mut add = |fd, events| {
            let slot = fds.len();
            fds.push(pollfd(fd, events));
            slot
        };
        // Up to two bytes (ready, then possibly failure) fit in the pipe.
        // Only the close-on-exec hangup completes startup. An exec request
        // can also check the nonblocking pipe directly via can_exec().
        let startup = startup.map(|s| add(s.ack.as_raw_fd(), 0));
        let pidfd = pidfd.map(|fd| add(fd.as_raw_fd(), libc::POLLIN));
        if pidfd.is_none() {
            *timeout = (*timeout).min(fallback_ms);
        }
        Self { startup, pidfd }
    }

    fn startup_ready(&self, fds: &[libc::pollfd]) -> bool {
        self.startup
            .and_then(|slot| fds.get(slot))
            .is_some_and(|fd| fd.revents != 0)
    }

    fn should_reap(&self, fds: &[libc::pollfd]) -> bool {
        self.pidfd
            .and_then(|slot| fds.get(slot))
            .is_none_or(|fd| fd.revents != 0)
    }
}

impl Container {
    // The ready byte is sent only after the job has entered its root and
    // dropped capabilities. EOF then confirms exec closed the ack descriptor.
    fn refresh_startup(&mut self) -> Result<()> {
        if let Some(startup) = &mut self.startup {
            match startup.executed() {
                Ok(false) => return Ok(()),
                Ok(true) => {
                    self.ready = true;
                    if let Some(health) = &mut self.health {
                        health.begin();
                    }
                }
                Err(_) => {} // Startup failure goes through the usual wait path.
            }
            self.startup = None;
            if self.ready {
                if let Some(ports) = self.ports.as_mut() {
                    if let Err(e) = ports.start(&self.job.network, self.pidfd.as_ref()) {
                        self.relay_failed(e)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// A start that takes long must not look as if it hangs. The idle tick is
    /// enough to notice this.
    fn explain_wait(&mut self, id: &str) -> Result<()> {
        if self.startup.is_none() {
            return Ok(());
        }
        self.refresh_startup()?;
        if let Some(startup) = self.startup.as_mut().filter(|s| s.noticeable) {
            startup.noticeable = false;
            crate::runtime::occupied::announce(id);
        }
        Ok(())
    }

    fn relay_failed(&mut self, error: anyhow::Error) -> Result<()> {
        // A short job can exit between its exec acknowledgement and setns.
        // Preserve that result instead of reporting a relay failure.
        if self.reap(false)?.is_some() {
            return Ok(());
        }
        eprintln!("bolt: job lost its port relay: {error:#}");
        self.ready = false;
        self.ports = None;
        self.reap(true)?;
        Ok(())
    }

    /// Docker has no state between created and running. Requests that need
    /// the program wait here until it is clear whether it runs.
    fn starting(&mut self) -> Result<Option<Pending>> {
        self.refresh_startup()?;
        let startup = self.startup.as_mut();
        Ok(startup.map(|s| Pending::Replay(s.waiter.get_or_insert_default().clone())))
    }

    fn can_exec(&mut self) -> Result<bool> {
        self.refresh_startup()?;
        Ok(self.ready
            && self.stopping.is_none()
            && self.exit.get().is_none()
            && self.reap(false)?.is_none())
    }

    /// A killed process normally ends at once. Otherwise there is no result
    /// yet and the event loop collects it later.
    fn reap(&mut self, stop: bool) -> Result<Option<i32>> {
        if let Some(health) = self.health.as_mut().filter(|_| stop) {
            health.cancel();
        }
        let Some(child) = self.child.as_mut() else {
            // An earlier server already collected this result.
            return self.exit.get().map(Some).context("not started");
        };
        let code = if stop {
            child.stop_within(reaper::PATIENCE)?
        } else {
            child.try_wait()?
        };
        if let Some(status) = code.filter(|_| self.exit.get().is_none()) {
            self.startup = None;
            self.ports = None;
            self.job.network.deactivate();
            self.logs.drain(None);
            self.logs.finish();
            let finished = SystemTime::now();
            self.finished = Some(finished);
            self.events.exit(status, finished);
            if let Some(health) = &mut self.health {
                health.end();
            }
            self.pidfd = None;
            self.mount_pin = None;
            self.paused = false;
            self.pausing = None;
            self.adoption = None;
            self.unlimited = None;
            self.exit.set(code);
            let uptime = self.started.and_then(|at| finished.duration_since(at).ok());
            self.plan_restart(status, uptime.unwrap_or_default());
            self.changed();
            if let Some(stop) = self.stopping.take() {
                if stop.requested {
                    self.events.record("stop", finished);
                }
                stop.done.set(Some(true));
            }
        }
        Ok(code)
    }
}

// A waiting client keeps the exit code even if a second client removes the record.
type Exit = Rc<Cell<Option<i32>>>;
type PullStatus = Rc<Cell<Option<bool>>>;
#[derive(Debug)]
enum Pending {
    Job(Exit),
    NextExit(Exit),
    /// A stop or pause in progress.
    Stopped(Rc<Cell<Option<bool>>>),
    Restarted(restart::Completion),
    /// Handle the retained request again once this has a value.
    Replay(PullStatus),
    Report(purge::Report),
    /// Handle the retained request again at this time.
    Later(Instant),
    Logs(logs::Follower),
    Events(Box<events::Stream>),
    Stats(Box<stats::Stream>),
    Saved(saving::Later),
    PrunedNetworks(Vec<(String, saving::Later)>),
}

impl Pending {
    /// A container waits for attached clients, so that they may pause.
    fn attached(&self) -> bool {
        matches!(self, Self::Logs(stream) if stream.attached())
    }

    fn wake(&self, timeout: &mut i32) {
        let ready = match self {
            Self::Job(exit) | Self::NextExit(exit) => exit.get().is_some(),
            Self::Replay(status) | Self::Stopped(status) => status.get().is_some(),
            Self::Restarted(status) => status.get().is_some(),
            Self::Report(report) => report.borrow().is_some(),
            Self::Logs(stream) => return stream.wake(timeout),
            Self::Events(stream) => return stream.wake(timeout),
            Self::Later(when) => {
                let left = when.saturating_duration_since(Instant::now());
                let ms = left.as_nanos().div_ceil(1_000_000) as i32;
                *timeout = (*timeout).min(ms);
                return;
            }
            Self::Stats(stream) => return stream.wake(timeout),
            Self::Saved(answer) => answer.borrow().is_some(),
            Self::PrunedNetworks(items) => items.iter().all(|(_, reply)| reply.borrow().is_some()),
        };
        if ready {
            *timeout = 0;
        }
    }
}

#[derive(Debug)]
enum Reply {
    Http(u16, Value),
    Wait(Pending),
    Ping { head: bool },
    Logs(Vec<u8>, bool, bool),
    Exec(exec::Attached),
}
use Reply::Http;

fn error(code: u16, msg: &str) -> Reply {
    Http(code, json!({"message":msg}))
}

// Keep option keys literal and reject duplicates. Decode values only for
// fields that support escaping, after separating the query pairs.
fn query_args(query: &str) -> Result<HashMap<&str, &str>> {
    query_args_with_limit(query, 4)
}

fn query_args_with_limit(query: &str, limit: usize) -> Result<HashMap<&str, &str>> {
    let mut args = HashMap::new();
    if !query.is_empty() {
        for pair in query.split('&') {
            let (name, value) = pair.split_once('=').context("expected key=value")?;
            ensure!(args.insert(name, value).is_none(), "duplicate query option");
            ensure!(args.len() <= limit, "too many query options");
        }
    }
    Ok(args)
}

fn is_id_prefix(s: &str) -> bool {
    (12..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn requested_name(query: &str) -> Result<Box<str>> {
    let mut args = query_args(query)?;
    let encoded = args.remove("name").context("expected a container name")?;
    ensure!(args.is_empty(), "unsupported container name query");
    container_name(encoded)
}

fn container_name(encoded: &str) -> Result<Box<str>> {
    let mut name = filters::decode_query_value(encoded)?;
    if name.starts_with('/') {
        name.remove(0);
    }
    ensure!(
        name.len() >= 2,
        "container name must be at least two characters"
    );
    crate::mounts::validate_name(&name).context("invalid container name")?;
    // A name must never shadow an ID, a short ID, or an automatic name,
    // including those of containers that might be created later.
    ensure!(
        !is_id_prefix(&name)
            && !name
                .strip_prefix("bolt-")
                .is_some_and(|s| s.len() == 12 && is_id_prefix(s)),
        "container name is reserved for IDs or generated names"
    );
    Ok(name.into_boxed_str())
}

/// Minor versions of the Docker API that clients may ask for. None of the
/// operations here changed in an incompatible way between them.
const OLDEST: u32 = 24;
const NEWEST: u32 = 44;
/// The Docker Engine release that brought API 1.44. Clients such as
/// Testcontainers for Java compare Version with Docker releases; Bolt's own
/// version is in BoltVersion and Components.
const ENGINE: &str = "25.0.0";

/// The path without an API version, starting with a slash.
fn unversioned(path: &str) -> Result<&str> {
    let Some((version, _)) = path
        .strip_prefix("/v")
        .and_then(|tail| tail.split_once('/'))
        .filter(|(version, _)| version.starts_with(|c: char| c.is_ascii_digit()))
    else {
        return Ok(path);
    };
    let minor = version
        .strip_prefix("1.")
        .and_then(|minor| minor.parse::<u32>().ok())
        .with_context(|| format!("invalid API version {version:?}"))?;
    ensure!(
        minor >= OLDEST,
        "client version {version} is too old. Minimum supported API version is 1.{OLDEST}"
    );
    ensure!(
        minor <= NEWEST,
        "client version {version} is too new. Maximum supported API version is 1.{NEWEST}"
    );
    Ok(&path[version.len() + 2..])
}

fn boolean(value: Option<&str>) -> Result<bool> {
    match value {
        // Python writes its own spelling.
        Some("1" | "true" | "True") => Ok(true),
        None | Some("" | "0" | "false" | "False") => Ok(false),
        _ => anyhow::bail!("expected boolean query option"),
    }
}

fn command_array(value: &Value, field: &str) -> Result<Option<Vec<OsString>>> {
    if value.is_null() {
        return Ok(None);
    }
    let args = value
        .as_array()
        .with_context(|| format!("{field} must be an array"))?;
    let mut result = Vec::with_capacity(args.len());
    for arg in args {
        let arg = arg
            .as_str()
            .with_context(|| format!("{field} arguments must be strings"))?;
        result.push(arg.into());
    }
    Ok(Some(result))
}

// Parsing must have no registry side effects, even for a deferred tag.
fn parse_create(body: &[u8]) -> Result<(String, runtime::Job, CreateOptions)> {
    let mut v: Value = serde_json::from_slice(body)?;
    let labels = labels::Labels::parse(body, &v)?;
    let restart = policy::Rule::take(&mut v)?;
    let log = logconfig::Config::take(&mut v)?;
    docker::strip_defaults(&mut v)?;
    let obj = v.as_object().context("expected JSON object")?;
    let mut options = CreateOptions {
        labels,
        restart,
        log,
        stdio: stdio::Config::parse(&v)?,
        stop: signals::Config::parse(&v)?,
        health: health::Config::parse(&v["Healthcheck"])?.map(Box::new),
        ..CreateOptions::default()
    };
    for (i, field) in ["AttachStdout", "AttachStderr"].iter().enumerate() {
        if let Some(value) = obj.get(*field) {
            options.attach[i] = value
                .as_bool()
                .context("output attachment must be boolean")?;
        }
    }
    if let Some(field) = obj.keys().find(|k| {
        !matches!(
            k.as_str(),
            "Image"
                | "Cmd"
                | "Entrypoint"
                | "HostConfig"
                | "ExposedPorts"
                | "NetworkingConfig"
                | "User"
                | "WorkingDir"
                | "Env"
                | "Labels"
                | "Hostname"
                | "Domainname"
                | "MacAddress"
                | "StopSignal"
                | "StopTimeout"
                | "AttachStdout"
                | "AttachStderr"
                | "AttachStdin"
                | "OpenStdin"
                | "StdinOnce"
                | "Tty"
                | "Volumes"
                | "Healthcheck"
        )
    }) {
        anyhow::bail!("unsupported create option {field:?}");
    }
    let host = v["HostConfig"].as_object().context("expected HostConfig")?;
    options.ports = ports::Config::parse(&v)?;
    if let Some(field) = host.keys().find(|k| {
        !matches!(
            k.as_str(),
            "NetworkMode"
                | "ReadonlyRootfs"
                | "Init"
                | "AutoRemove"
                | "ConsoleSize"
                | "Binds"
                | "Mounts"
                | "Tmpfs"
                | "VolumesFrom"
                | "VolumeDriver"
                | "PortBindings"
                | "PublishAllPorts"
                | "Dns"
                | "DnsSearch"
                | "DnsOptions"
                | "ExtraHosts"
                | "Links"
                | "GroupAdd"
                | "CapAdd"
                | "CapDrop"
                | "Privileged"
                | "SecurityOpt"
                | "MaskedPaths"
                | "ReadonlyPaths"
        ) && !crate::limits::HOST_FIELDS.contains(&k.as_str())
    }) {
        anyhow::bail!("unsupported HostConfig option {field:?}");
    }
    let tag = v["Image"].as_str().context("missing image")?;
    crate::image::name::validate(tag)?;
    let mut argv = vec![];
    let mut opt = |key: &str, val: &Value| -> Result<()> {
        argv.push(OsString::from(key));
        argv.push(OsString::from(
            val.as_str().context("option must be a string")?,
        ));
        Ok(())
    };
    for (field, key) in [("WorkingDir", "-w"), ("Hostname", "--hostname")] {
        if let Some(value) = obj.get(field) {
            opt(key, value)?;
        }
    }
    if let Some(env) = obj.get("Env") {
        for kv in env.as_array().context("Env must be an array")? {
            opt("-e", kv)?;
        }
    }
    argv.push(tag.into());
    argv.extend(command_array(&v["Cmd"], "Cmd")?.unwrap_or_default());
    let mut entrypoint = command_array(&v["Entrypoint"], "Entrypoint")?;
    use std::os::unix::ffi::OsStrExt;
    ensure!(
        argv.iter()
            .chain(entrypoint.iter().flatten())
            .all(|arg| !arg.as_bytes().contains(&0)),
        "NUL in create option or command"
    );
    let (tag, mut job) = job_from(argv)?;
    if let Some(user) = obj.get("User") {
        job.user = crate::config::User::parse(user.as_str().context("User must be a string")?)?;
    }
    if let Some(args) = &mut entrypoint {
        // The API's [] clears only the entrypoint. A nonempty override
        // (including [""]) also discards the default command.
        job.clear_cmd = !args.is_empty();
        if args.first().is_some_and(|arg| arg.is_empty()) {
            ensure!(args.len() == 1, "empty entrypoint executable");
            // Docker's --entrypoint "" sends [""], discarding both defaults.
            ensure!(
                !job.args.is_empty(),
                "clearing entrypoint requires a command"
            );
            args.clear();
        }
    }
    job.entrypoint = entrypoint;
    if host.get("NetworkMode").is_some_and(|mode| mode == "host") && !obj.contains_key("Hostname") {
        job.hostname = runtime::hostname()?;
    }
    if let Some(config) = &options.ports {
        config.configure(&mut job.network)?;
    }
    resolver::configure(&v, &mut job.network)?;
    if host.len() == 1 && !obj.contains_key("Volumes") {
        return Ok((tag, job, options));
    }
    options.mounts = mounts::Info::parse(&v, &mut job.mounts)?;
    if let Some(value) = host.get("AutoRemove") {
        options.auto_remove = value.as_bool().context("AutoRemove must be a boolean")?;
    }
    for group in strings(host, "GroupAdd")? {
        job.groups.push(crate::config::group(group)?);
    }
    for name in strings(host, "CapAdd")? {
        let name = runtime::capabilities::name(name)?;
        job.privileges.add.push(name);
    }
    for name in strings(host, "CapDrop")? {
        let name = runtime::capabilities::name(name)?;
        job.privileges.drop.push(name);
    }
    for option in strings(host, "SecurityOpt")? {
        job.privileges.security(option)?;
    }
    if runtime::paths::unconfined(&v["HostConfig"])? {
        job.privileges.paths_unconfined = true;
    }
    if let Some(value) = host.get("Privileged") {
        job.privileges.privileged = value.as_bool().context("Privileged must be a boolean")?;
    }
    if let Some(value) = host.get("ReadonlyRootfs") {
        job.read_only = value
            .as_bool()
            .context("ReadonlyRootfs must be a boolean")?;
    }
    if let Some(value) = host.get("Init") {
        job.init = value.as_bool().context("Init must be a boolean")?;
    }
    crate::limits::parse_host(host, &mut job.limits)?;
    // Apply the CLI's range checks before a deferred pull can run. Delegation
    // and kernel enforcement are checked at start, as for the CLI.
    job.limits.validate()?;
    Ok((tag, job, options))
}

// A first-use image pull can wait on a separate process's tag lock, the
// network, or a large layer. Never perform that work on the event loop.
const MAX_PULLS: usize = 4;
const PULL_TIMEOUT: Duration = Duration::from_secs(300);

struct Pull {
    child: Child,
    status: PullStatus,
    deadline: Instant,
    _scratch: registry::Temp,
}

impl Pull {
    fn start(base: &Path, tag: &str) -> Result<Self> {
        let scratch = registry::Temp::new(base)?;
        // The child gets its own process group, including any credential helpers.
        // /proc/self/exe pins this daemon version across an on-disk upgrade.
        let child = Command::new("/proc/self/exe")
            .args(["--resolve-pending", tag])
            .arg(&scratch.0)
            .env("BOLT_HOME", base)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()?;
        Ok(Self {
            child,
            status: PullStatus::default(),
            deadline: Instant::now() + PULL_TIMEOUT,
            _scratch: scratch,
        })
    }

    fn running(&mut self, tag: &str, now: Instant) -> bool {
        match self.child.try_wait() {
            Ok(Some(status)) => self.status.set(Some(status.success())),
            Ok(None) if now < self.deadline => return true,
            Ok(None) => eprintln!("bolt: timed out resolving {tag}"),
            Err(e) => eprintln!("bolt: failed to monitor pull for {tag}: {e}"),
        }
        false
    }
}

impl Drop for Pull {
    fn drop(&mut self) {
        if self.status.get().is_none() {
            // SAFETY: the unreaped worker owns this process group ID. Kill
            // its descendants before reclaiming the private staging tree.
            let pgid = self.child.id() as libc::pid_t;
            if unsafe { libc::kill(-pgid, libc::SIGKILL) } != 0 {
                let _ = self.child.kill();
            }
            let _ = self.child.wait();
            self.status.set(Some(false));
        }
    }
}

#[derive(Default)]
struct State {
    records: records::Records,
    saving: Vec<saving::Saving>,
    reclaimer: reclaim::Reclaimer,
    files: files::Helpers,
    bridges: networks::Bridges,
    // Drop order matters. Reap every exec before waiting on namespace PID 1.
    execs: HashMap<String, exec::Record>,
    jobs: HashMap<String, Container>,
    events: events::Journal,
    retirement: retirement::Retirement,
    standby: standby::Reserve,
    shares: mounts::Shares,
    auto_remove: Vec<(String, Exit)>,
    /// Killed containers that are removed as soon as they have ended.
    // With the choice to delete unnamed volumes, too.
    removals: Vec<(String, bool, PullStatus)>,
    restarts: Vec<restart::Request>,
    cgroups: crate::limits::Setup,
    /// The server has asked for cgroups, or found out that there are none.
    claimed: bool,
    pulls: HashMap<String, Pull>,
    transfers: transfer::Transfers,
    purges: purge::Purges,
    next: u64,
}
impl State {
    // Relieve descriptor pressure even when a helper exited between this
    // turn's cleanup pass and accept. Running jobs hold their own namespaces.
    fn recover_pressure(&mut self, e: &io::Error) -> bool {
        if !standby::pressure(e) {
            return false;
        }
        let mut freed = self.retirement.discard() || self.standby.active();
        self.standby.pause();
        for c in self.jobs.values_mut() {
            freed |= c.mount_pin.take().is_some();
        }
        freed
    }

    fn advance_removals(&mut self, base: &Path) {
        for (id, volumes, done) in std::mem::take(&mut self.removals) {
            let running = |c: &Container| c.child.is_some() && c.exit.get().is_none();
            if self.jobs.get(&id).is_some_and(running) {
                self.removals.push((id, volumes, done));
            } else {
                self.remove(base, &id, volumes);
                done.set(Some(true));
            }
        }
    }

    /// Remove a container that does not run, with everything it owns.
    fn remove(&mut self, base: &Path, id: &str, volumes: bool) {
        let Some(mut container) = self.jobs.remove(id) else {
            return;
        };
        if container.child.is_none() && container.exit.get().is_none() {
            container.exit.set(Some(125));
        }
        if let Some(removed) = &container.removed {
            removed.set(container.exit.get());
        }
        self.execs.retain(|_, r| r.owner != id);
        container.events.record("destroy", SystemTime::now());
        self.cancel_restart(id);
        // An in-memory root goes to the cleanup helper, files on disk to the
        // reclaim helper.
        self.standby.release_layer(&mut container.job);
        let entries = std::mem::take(&mut container.job.mounts);
        self.discard(id, container);
        if volumes {
            self.remove_anonymous(base, &entries);
        }
    }

    // Only opted-in jobs need an extra reference. Avoid scanning the job
    // table for the common explicit-removal path. Waiters and log followers
    // own their copies of the terminal status and final output.
    fn remove_exited(&mut self, base: &Path) {
        // Dispatch accepted restarts before a subsequent client can prune
        // or reuse a container whose previous process has just exited.
        self.advance_restarts();
        self.advance_removals(base);
        if self.auto_remove.is_empty() {
            return;
        }
        let mut removed = Vec::new();
        self.auto_remove.retain(|(id, exit)| {
            if exit.get().is_none() {
                return true;
            }
            if let Some(mut c) = self.jobs.remove(id) {
                c.logs.remove();
                c.events.record("destroy", SystemTime::now());
                self.execs.retain(|_, r| r.owner != *id);
                removed.push((id.clone(), c));
            }
            false
        });
        for (id, container) in removed {
            self.forget(base, &id, container);
        }
    }

    /// Drop a record together with the files and volumes that only it could
    /// name.
    fn forget(&mut self, base: &Path, id: &str, mut container: Container) {
        let entries = std::mem::take(&mut container.job.mounts);
        // It has files of its own if any were copied in beforehand.
        if container.job.restart_layer.is_some() {
            self.discard(id, container);
        } else {
            drop(container);
        }
        self.remove_anonymous(base, &entries);
    }

    fn name_taken(&self, name: &str) -> bool {
        self.jobs
            .values()
            .any(|c| c.custom_name.as_deref() == Some(name))
            || self.container_name_reserved(name)
    }

    // The usual full-ID request needs no allocation or job-table scan.
    // Expand only unique aliases. Unresolved or ambiguous aliases stay
    // unchanged and cannot match a key in the full-ID table.
    fn expand_id<'a>(&self, requested: &'a str, allow_prefix: bool) -> Cow<'a, str> {
        if requested.len() == 64 && is_id_prefix(requested) {
            return Cow::Borrowed(requested);
        }
        let generated = requested.strip_prefix("bolt-");
        let mut ids = self.jobs.iter().filter_map(|(id, c)| {
            let matches_name = match c.custom_name.as_deref() {
                Some(name) => name == requested,
                None => generated == Some(&id[..12]),
            };
            (matches_name || (allow_prefix && requested.len() >= 12 && id.starts_with(requested)))
                .then_some(id)
        });
        match (ids.next(), ids.next()) {
            (Some(id), None) => Cow::Owned(id.clone()),
            _ => Cow::Borrowed(requested),
        }
    }

    fn new_id(&mut self, created: SystemTime) -> String {
        self.next += 1;
        // The first 12 characters must distinguish even adjacent IDs
        // because Docker prints those characters in its default view.
        let mut digest = Sha256::new();
        digest.update(std::process::id().to_be_bytes());
        digest.update(self.next.to_be_bytes());
        digest.update(
            created
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .to_be_bytes(),
        );
        format!("{:x}", digest.finalize())
    }

    fn lookup(
        &mut self,
        base: &Path,
        tag: &str,
    ) -> std::result::Result<(Resolved, Vec<String>), Reply> {
        crate::image::name::validate(tag).map_err(|e| error(400, &e.to_string()))?;
        if let Ok(image) = crate::image::resolve(base, tag) {
            return Ok((image, Vec::new()));
        }
        if !matches!(crate::image::present(base, "pending", tag), Ok(false)) {
            if let Some(pull) = self.pulls.get(tag) {
                return Err(Reply::Wait(Pending::Replay(pull.status.clone())));
            }
            if self.pulls.len() >= MAX_PULLS {
                return Err(error(503, "too many concurrent image pulls"));
            }
            let pull = Pull::start(base, tag).map_err(|e| {
                eprintln!("bolt: starting pull for {tag}: {e:#}");
                error(500, "could not launch image resolver")
            })?;
            let status = pull.status.clone();
            self.pulls.insert(tag.into(), pull);
            return Err(Reply::Wait(Pending::Replay(status)));
        }
        // Retry exact lookup in case another process just published it,
        // then consider a materialized :latest or a unique image ID.
        match images::local_source(base, tag) {
            Ok(images::Source::Found(image, names)) => Ok((*image, names)),
            Ok(images::Source::Missing) => Err(error(404, &format!("No such image: {tag}"))),
            Ok(images::Source::Ambiguous) => Err(error(409, "ambiguous image ID")),
            Err(e) => {
                eprintln!("bolt: resolving image {tag}: {e:#}");
                Err(error(500, "failed to resolve local image"))
            }
        }
    }

    #[cfg(test)]
    fn dispatch(&mut self, base: &Path, method: &str, url: &str, body: &[u8]) -> Result<Reply> {
        self.dispatch_http(base, method, url, body, false)
    }

    fn dispatch_http(
        &mut self,
        base: &Path,
        method: &str,
        url: &str,
        body: &[u8],
        upgrade: bool,
    ) -> Result<Reply> {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let path = unversioned(path)?;
        let path = path.strip_prefix('/').unwrap_or(path);
        if path == "volumes" || path.starts_with("volumes/") {
            return self.volume_request(base, method, path, query, body);
        }
        if let Some(tail) = path.strip_prefix("exec/") {
            return self.exec_request(method, tail, query, body, upgrade);
        }
        if let ("POST", Some(id)) = (
            method,
            path.strip_prefix("containers/")
                .and_then(|p| p.strip_suffix("/exec")),
        ) {
            ensure!(query.is_empty(), "unsupported exec query");
            return self.create_exec(id, body);
        }
        if method == "POST" && path == "networks/create" {
            return self.create_network(body, query);
        }
        if method == "POST" && path == "networks/prune" {
            ensure!(
                body.is_empty() || docker::repeats_query(body, query)?,
                "unexpected prune body"
            );
            return self.prune_networks(query);
        }
        if let ("POST", Some(tail)) = (method, path.strip_prefix("networks/")) {
            ensure!(query.is_empty(), "unsupported network query");
            return self.network_action(tail, body);
        }
        ensure!(
            body.is_empty()
                || (method == "POST"
                    && (path == "containers/create"
                        || (path.starts_with("containers/") && path.ends_with("/update"))
                        || docker::repeats_query(body, query)?)),
            "unexpected request body for this operation"
        );
        match (method, path) {
            ("HEAD" | "GET", "_ping") => {
                ensure!(query.is_empty(), "unsupported ping query");
                return Ok(Reply::Ping {
                    head: method == "HEAD",
                });
            }
            ("DELETE", p) if p.starts_with("networks/") => {
                return self.remove_network(&p[9..], query)
            }
            ("GET", "networks") => return self.network_list(query),
            ("GET", p) if p.starts_with("networks/") => {
                return self.network_inspect(&p[9..], query)
            }
            ("GET", "containers/json") => return self.list(base, query),
            ("POST", "containers/prune") => return self.prune(query),
            ("GET", "images/json") => return self.image_list(base, query),
            ("POST", p) if p.starts_with("images/") && p.ends_with("/tag") => {
                return images::tag(base, p, query);
            }
            ("GET", "events") => return self.events.subscribe(query),
            ("GET", "info") => return self.info(base, query),
            ("GET", "version") => {
                ensure!(query.is_empty(), "unsupported version query");
                let ver = env!("CARGO_PKG_VERSION");
                return Ok(Http(
                    200,
                    json!({"Version":ENGINE,"BoltVersion":ver,"Platform":{"Name":"Bolt"},
                    "Components":[{"Name":"Engine","Version":ENGINE},{"Name":"Bolt","Version":ver}],
                    "ApiVersion":format!("1.{NEWEST}"),"MinAPIVersion":format!("1.{OLDEST}"),"Os":"linux",
                    "Arch":if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" },"KernelVersion":info::kernel_release().unwrap_or_default(),
                    "GitCommit":"","GoVersion":"","Experimental":false}),
                ));
            }
            ("GET", p) if p.starts_with("images/") && p.ends_with("/json") => {
                ensure!(query.is_empty(), "unsupported image query");
                let name = &images::path_name(p, "/json")?;
                let (image, names) = match self.lookup(base, name) {
                    Ok(p) => p,
                    Err(reply) => return Ok(reply),
                };
                return Ok(match image.inspect(name) {
                    Ok(mut details) => {
                        if let Some(size) = image.known_size(base)? {
                            details["Size"] = json!(size);
                        }
                        details["RepoTags"] = if names.is_empty() {
                            json!([crate::image::stored_name(base, name)?])
                        } else {
                            json!(names)
                        };
                        Http(200, details)
                    }
                    Err(e) => {
                        eprintln!("bolt: inspecting image {name}: {e:#}");
                        error(500, "failed to inspect local image, reimport this image")
                    }
                });
            }
            ("POST", "containers/create") => return self.create_container(base, query, body),
            _ => {}
        }
        let Some(tail) = path.strip_prefix("containers/") else {
            return Ok(error(404, "unknown endpoint"));
        };
        let (requested, action) = tail.split_once('/').unwrap_or((tail, ""));
        let id = self.expand_id(requested, true);
        let id = id.as_ref();
        match (method, action) {
            ("POST", "start") => {
                ensure!(query.is_empty(), "unsupported start query");
                return self.start_container(id, false);
            }
            ("POST", "restart") => return self.restart(id, query),
            _ => {}
        }
        if let Some(reply) = self.resource_request(id, method, action, query, body) {
            return reply;
        }
        let Some(c) = self.jobs.get_mut(id) else {
            return Ok(error(404, "unknown or ambiguous container"));
        };
        match (method, action) {
            ("GET", "json") => return c.inspect(id, query),
            ("GET", "logs") => {
                if !c.options.log.stores() {
                    return Ok(error(
                        501,
                        "configured logging driver does not support reading",
                    ));
                }
                let running = c.child.is_some() && c.exit.get().is_none();
                return c.logs.reply(query, running.then_some(&c.exit));
            }
            ("POST", "resize") => {
                let size = exec::resize_size(query)?;
                ensure!(c.options.stdio.terminal.is_some(), "job has no terminal");
                if c.child.is_none() || c.exit.get().is_some() {
                    return Ok(error(409, "container is not running"));
                }
                c.logs.resize(size)?;
                c.options.stdio.terminal = Some(size);
                return Ok(Http(200, Value::Null));
            }
            ("POST", "attach") => {
                ensure!(upgrade, "attach requires HTTP upgrade");
                if c.exit.get().is_some() {
                    return Ok(error(409, "job already exited"));
                }
                return c.logs.attach(query, &c.exit);
            }
            ("POST", "rename") => {
                let name = requested_name(query)?;
                ensure!(
                    c.custom_name.as_ref() != Some(&name),
                    "container already has that name"
                );
                if self.name_taken(&name) {
                    return Ok(error(409, "container name is already in use"));
                }
                // Keep the record and immutable ID used by execs and waiters.
                let c = self.jobs.get_mut(id).unwrap();
                networks::rename(&mut c.job.network, Some(&name))?;
                let (ticket, old) = records::rename(&mut self.records, id, c, name);
                let step = saving::Step::Rename(id.to_owned(), old);
                return Ok(self.after_saving(ticket, step));
            }
            ("POST", "wait") => {
                if query == "condition=removed" {
                    let signal = if c.options.auto_remove {
                        c.exit.clone()
                    } else {
                        c.removed.get_or_insert_default().clone()
                    };
                    return Ok(Reply::Wait(Pending::NextExit(signal)));
                }
                if query == "condition=next-exit" {
                    if c.exit.get().is_some() {
                        return Ok(error(409, "job already exited"));
                    }
                    return Ok(Reply::Wait(Pending::NextExit(c.exit.clone())));
                }
                ensure!(
                    query.is_empty() || query == "condition=not-running",
                    "unsupported wait condition"
                );
                return Ok(match c.reap(false)? {
                    Some(code) => exited(code),
                    // Docker attach waits for a subscription acknowledgement
                    // before opening the upgraded output connection.
                    None if query.is_empty() => Reply::Wait(Pending::NextExit(c.exit.clone())),
                    None => Reply::Wait(Pending::Job(c.exit.clone())),
                });
            }
            ("POST", "stop" | "kill") => {
                let reply = c.control(action == "stop", query)?;
                // A later, accepted shutdown supersedes a pending relaunch.
                if matches!(reply, Reply::Wait(Pending::Stopped(_)) | Http(304, _)) {
                    self.cancel_restart(id);
                }
                return Ok(reply);
            }
            ("DELETE", "") => {
                let mut volumes = false;
                let force = if query.is_empty() {
                    false
                } else {
                    let mut args = query_args(query)?;
                    let force = boolean(args.remove("force"))?;
                    volumes = boolean(args.remove("v"))?;
                    ensure!(
                        !boolean(args.remove("link"))?,
                        "container links are unsupported"
                    );
                    ensure!(args.is_empty(), "unsupported delete query");
                    force
                };
                if c.restarting() {
                    if !force {
                        return Ok(policy::denied(id, "remove"));
                    }
                    c.cancel_retry();
                }
                if force {
                    exec::stop_for(&mut self.execs, id)?;
                }
                if c.child.is_some() && c.reap(force)?.is_none() {
                    if !force {
                        return Ok(error(409, "still running"));
                    }
                    c.ready = false;
                    self.cancel_restart(id);
                    let done = PullStatus::default();
                    // Several clients can ask for it, and one of them for the
                    // volumes, too.
                    for removal in self.removals.iter_mut().filter(|r| r.0 == id) {
                        removal.1 |= volumes;
                    }
                    self.removals.push((id.to_owned(), volumes, done.clone()));
                    return Ok(Reply::Wait(Pending::Stopped(done)));
                }
                self.remove(base, id, volumes);
            }
            _ => return Ok(error(404, "unsupported operation")),
        }
        Ok(Http(204, Value::Null))
    }
}

/// An optional array of strings. The total request size already has a limit.
fn strings<'a>(host: &'a serde_json::Map<String, Value>, field: &str) -> Result<Vec<&'a str>> {
    let Some(values) = host.get(field).filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let values = values
        .as_array()
        .filter(|values| values.len() <= 256)
        .with_context(|| format!("{field} must be a short array"))?;
    values
        .iter()
        .map(|v| {
            v.as_str()
                .with_context(|| format!("{field} entries must be strings"))
        })
        .collect()
}

fn exited(code: i32) -> Reply {
    Http(200, json!({"StatusCode":code}))
}

const MAX_HEADER: usize = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;
const MAX_CLIENTS: usize = 128;
// Pending waits, deferred pulls, live logs and attached exec streams share a cap.
// Leave connections available for stop, kill and removal.
const MAX_WAITERS: usize = 96;
// Permit graceful stops when every ordinary wait slot is occupied. Leave
// at least 16 sockets for short requests, including forced removal.
const MAX_WITH_STOPS: usize = 112;
const IO_TIMEOUT: Duration = Duration::from_secs(15);

struct Request<'a> {
    method: &'a str,
    path: &'a str,
    body: &'a [u8],
    consumed: usize,
    close: bool,
    upgrade: bool,
    /// A body that does not have to fit into memory.
    upload: Option<files::Body<'a>>,
}

// Only consume complete, unambiguous frames. Leave pipelined bytes for the
// next turn, including when a wait response has to be deferred.
fn parse(input: &[u8]) -> Result<Option<Request<'_>>> {
    let mut fields = [httparse::EMPTY_HEADER; 48];
    let mut req = httparse::Request::new(&mut fields);
    let httparse::Status::Complete(header) = req.parse(&input[..input.len().min(MAX_HEADER)])?
    else {
        ensure!(input.len() < MAX_HEADER, "header too large");
        return Ok(None);
    };
    ensure!(
        input[..header].ends_with(b"\r\n\r\n"),
        "invalid header terminator"
    );
    let path = req.path.context("path")?;
    ensure!(path.starts_with('/'), "expected absolute API path");
    let mut length = None;
    let mut close = req.version != Some(1);
    let mut upgrade = false;
    let mut conn_upgrade = false;
    let route = unversioned(path).unwrap_or(path);
    let route = route.split('?').next().unwrap_or(route);
    let upload = matches!(
        files::route(req.method.unwrap_or_default(), route),
        Some((_, crate::files::Operation::Write))
    );
    let mut chunked = false;
    let mut expect = false;
    for item in req.headers.iter() {
        if upload && item.name.eq_ignore_ascii_case("transfer-encoding") {
            ensure!(
                !chunked && item.value.eq_ignore_ascii_case(b"chunked"),
                "unsupported HTTP framing"
            );
            chunked = true;
            continue;
        }
        if upload && item.name.eq_ignore_ascii_case("expect") {
            ensure!(
                item.value.eq_ignore_ascii_case(b"100-continue"),
                "unsupported HTTP framing"
            );
            expect = true;
            continue;
        }
        ensure!(
            !item.name.eq_ignore_ascii_case("transfer-encoding")
                && !item.name.eq_ignore_ascii_case("expect"),
            "unsupported HTTP framing"
        );
        if item.name.eq_ignore_ascii_case("content-length") {
            ensure!(length.is_none(), "duplicate length");
            ensure!(item.value.iter().all(u8::is_ascii_digit), "invalid length");
            length = Some(std::str::from_utf8(item.value)?.parse::<usize>()?);
        }
        if item.name.eq_ignore_ascii_case("upgrade") {
            ensure!(
                !upgrade && item.value.eq_ignore_ascii_case(b"tcp"),
                "unsupported HTTP upgrade"
            );
            upgrade = true;
        }
        if item.name.eq_ignore_ascii_case("connection") {
            conn_upgrade |= item
                .value
                .split(|b| *b == b',')
                .any(|s| s.trim_ascii().eq_ignore_ascii_case(b"upgrade"));
            close |= item
                .value
                .split(|b| *b == b',')
                .any(|s| s.trim_ascii().eq_ignore_ascii_case(b"close"));
        }
    }
    if upgrade || conn_upgrade {
        let route = &unversioned(path)?[1..];
        let (endpoint, _) = route.split_once('?').unwrap_or((route, ""));
        let mut pieces = endpoint.split('/');
        let valid = match (pieces.next(), pieces.next(), pieces.next(), pieces.next()) {
            (Some("exec"), Some(id), Some("start"), None) => !id.is_empty() && !route.contains('?'),
            (Some("containers"), Some(id), Some("attach"), None) => !id.is_empty(),
            _ => false,
        };
        ensure!(
            upgrade && conn_upgrade && !close && req.method == Some("POST") && valid,
            "only exec start and container attach support HTTP Upgrade"
        );
    }
    if upload {
        ensure!(!(chunked && length.is_some()), "ambiguous HTTP framing");
        let framing = if chunked {
            crate::files::http::Framing::Chunked
        } else {
            crate::files::http::Framing::Length(length.unwrap_or(0) as u64)
        };
        return Ok(Some(Request {
            method: req.method.context("method")?,
            path,
            body: &[],
            consumed: input.len(),
            close: true,
            upgrade: false,
            upload: Some(files::Body {
                received: &input[header..],
                framing,
                expect,
            }),
        }));
    }
    let n = length.unwrap_or(0);
    ensure!(n <= MAX_BODY, "request too large");
    let consumed = header + n;
    let Some(body) = input.get(header..consumed) else {
        return Ok(None);
    };
    Ok(Some(Request {
        method: req.method.context("method")?,
        path,
        body,
        consumed,
        close,
        upgrade,
        upload: None,
    }))
}

struct Client {
    stream: UnixStream,
    input: Vec<u8>,
    output: Vec<u8>,
    written: usize,
    close: bool,
    /// Set if the client may still be sending a request that was refused.
    refused: Option<refusal::Rest>,
    waiting: Option<Pending>,
    attached: Option<exec::Attached>,
    buffered: bool,
    ticket: Option<standby::Ticket>,
    deadline: Instant,
}

impl Client {
    fn new(stream: UnixStream) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            input: Vec::with_capacity(1024),
            output: Vec::with_capacity(512),
            written: 0,
            close: false,
            refused: None,
            waiting: None,
            attached: None,
            buffered: false,
            ticket: None,
            deadline: Instant::now() + IO_TIMEOUT,
        })
    }

    fn pending(&self) -> bool {
        self.waiting.is_some() || self.attached.is_some()
    }

    /// Answer a request that has not been read to its end, and close.
    fn refuse(&mut self) {
        self.close = true;
        self.refused = Some(refusal::Rest::default());
    }

    fn interest(&self, timeout: &mut i32) -> i16 {
        if self.ticket.is_some() {
            return 0;
        }
        if let Some(exec) = &self.attached {
            let mut events = if self.output.is_empty() {
                0
            } else {
                libc::POLLOUT
            };
            if exec.wants_input() && self.input.is_empty() {
                events |= libc::POLLIN;
            }
            events
        } else if let Some(Pending::Logs(stream)) = &self.waiting {
            let mut events = if self.output.is_empty() {
                0
            } else {
                libc::POLLOUT
            };
            if self.input.is_empty() && stream.wants_input() {
                events |= libc::POLLIN;
            }
            if self.output.is_empty() {
                stream.wake(timeout);
            }
            events
        } else if !self.output.is_empty() {
            libc::POLLOUT
        } else if let Some(pending) = &self.waiting {
            pending.wake(timeout);
            // poll still reports a disconnected peer while the job runs.
            0
        } else {
            if self.buffered {
                *timeout = 0;
            }
            if let Some(pause) = self.refused.as_ref().and_then(refusal::Rest::pause) {
                *timeout = (*timeout).min(pause.as_nanos().div_ceil(1_000_000) as i32);
                return 0;
            }
            libc::POLLIN
        }
    }

    fn respond(&mut self, reply: Reply) -> io::Result<()> {
        let mode = if self.close { "close" } else { "keep-alive" };
        self.deadline = Instant::now() + IO_TIMEOUT;
        let (code, value) = match reply {
            Reply::Ping { head } => {
                let body = if head { "" } else { "OK" };
                return write!(self.output, "HTTP/1.1 200 OK\r\nAPI-Version: 1.{NEWEST}\r\nOSType: linux\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: {mode}\r\n\r\n{body}");
            }
            Reply::Logs(bytes, truncated, tty) => {
                let kind = if tty { "raw" } else { "multiplexed" };
                write!(self.output, "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.docker.{kind}-stream\r\nX-Bolt-Logs-Truncated: {truncated}\r\nContent-Length: {}\r\nConnection: {mode}\r\n\r\n", bytes.len())?;
                self.output.extend_from_slice(&bytes);
                return Ok(());
            }
            Reply::Exec(attached) => {
                let status = if attached.upgrade {
                    "101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp"
                } else {
                    "200 OK\r\nConnection: close"
                };
                let kind = if attached.raw { "raw" } else { "multiplexed" };
                write!(self.output, "HTTP/1.1 {status}\r\nContent-Type: application/vnd.docker.{kind}-stream\r\n\r\n")?;
                self.attached = Some(attached);
                self.close = true;
                return Ok(());
            }
            Reply::Wait(Pending::Events(stream)) => {
                self.close = true;
                self.output.extend_from_slice(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
                self.waiting = Some(Pending::Events(stream));
                return Ok(());
            }
            Reply::Wait(Pending::Stats(stream)) => {
                if !stream.once() {
                    self.close = true;
                    self.output.extend_from_slice(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
                }
                self.waiting = Some(Pending::Stats(stream));
                return Ok(());
            }
            Reply::Wait(Pending::Logs(mut stream)) => {
                self.close = true;
                stream.start(&mut self.output)?;
                self.waiting = Some(Pending::Logs(stream));
                return Ok(());
            }
            Reply::Wait(pending) => {
                // Docker awaits these headers before sending start or attach
                // over another socket. Keep pipelined HTTP/1.1 requests valid.
                if matches!(pending, Pending::NextExit(_)) {
                    let framing = if self.close {
                        "Connection: close"
                    } else {
                        "Transfer-Encoding: chunked"
                    };
                    write!(
                        self.output,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{framing}\r\n\r\n"
                    )?;
                }
                self.waiting = Some(pending);
                return Ok(());
            }
            Http(code, value) => (code, value),
        };
        let reason = match code {
            200 => "OK",
            201 => "Created",
            204 => "No Content",
            304 => {
                return write!(
                    self.output,
                    "HTTP/1.1 304 Not Modified\r\nConnection: {mode}\r\n\r\n"
                )
            }
            403 => "Forbidden",
            404 => "Not Found",
            409 => "Conflict",
            500 => "Internal Server Error",
            501 => "Not Implemented",
            503 => "Service Unavailable",
            _ => "Bad Request",
        };
        let data = if code == 204 {
            String::new()
        } else {
            value.to_string()
        };
        write!(self.output, "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: {mode}\r\n\r\n{data}", data.len())
    }

    // Process at most one request per turn. A client cannot monopolize the
    // launcher by flooding it with pipelined requests or by ceasing to read.
    fn advance(
        &mut self,
        base: &Path,
        state: &mut State,
        events: i16,
        waiters: usize,
    ) -> io::Result<bool> {
        // A request that is handled again already counts as a waiter.
        let allow_stream = waiters < MAX_WAITERS + usize::from(self.waiting.is_some());
        let mut gone = libc::POLLERR | libc::POLLNVAL | libc::POLLHUP;
        if self.refused.is_some() && self.output.is_empty() {
            // Both sides have finished sending, but there can be input left.
            gone &= !libc::POLLHUP;
        }
        if events & gone != 0 {
            return Ok(false);
        }
        if let Some(ticket) = &self.ticket {
            let now = Instant::now();
            if now >= self.deadline {
                return Ok(false);
            }
            if !state.standby.release(ticket, now) {
                return Ok(true);
            }
        }
        if let Some(Pending::Replay(status)) = &self.waiting {
            let Some(ready) = status.get() else {
                return Ok(true);
            };
            self.waiting = None;
            if !ready {
                self.close = true;
                self.respond(error(500, "failed to resolve deferred image"))?;
                return Ok(true);
            }
            // Replay the retained frame against the newly published tag.
            // Neither create nor inspect has taken effect at this point.
            self.buffered = true;
            self.deadline = Instant::now() + IO_TIMEOUT;
        }
        if let Some(Pending::Later(when)) = &self.waiting {
            if Instant::now() < *when {
                return Ok(true);
            }
            self.waiting = None;
            self.buffered = true;
            self.deadline = Instant::now() + IO_TIMEOUT;
        }
        if let Some(Pending::Stats(stream)) = &mut self.waiting {
            if stream.once() {
                let Some(reply) = stream.single() else {
                    return Ok(true);
                };
                self.waiting = None;
                self.respond(reply)?;
            }
        }
        if let Some(Pending::Logs(follower)) = &mut self.waiting {
            if !follower.forward_input(&mut self.stream, &mut self.input, events)? {
                return Ok(false);
            }
        }
        if let Some(exec) = &mut self.attached {
            exec.forward_input(&mut self.stream, &mut self.input, events)?;
            if self.output.is_empty() {
                if !exec.frame(&mut self.output)? {
                    return Ok(false);
                }
                if self.output.is_empty() {
                    return Ok(true);
                }
                self.deadline = Instant::now() + IO_TIMEOUT;
            } else if events & libc::POLLOUT == 0 {
                // The command waits for its reader, however long it pauses.
                return Ok(true);
            }
        } else if let Some(
            pending @ (Pending::NextExit(_)
            | Pending::Logs(_)
            | Pending::Events(_)
            | Pending::Stats(_)),
        ) = &mut self.waiting
        {
            if self.output.is_empty() {
                match pending {
                    Pending::Events(stream) => {
                        if !stream.advance(&mut self.output)? {
                            self.waiting = None;
                        }
                        if self.output.is_empty() {
                            return Ok(self.waiting.is_some());
                        }
                    }
                    Pending::Stats(stream) => {
                        if !stream.advance(&mut self.output)? {
                            self.waiting = None;
                        }
                        if self.output.is_empty() {
                            return Ok(self.waiting.is_some());
                        }
                    }
                    Pending::Logs(stream) => {
                        if !stream.advance(&mut self.output)? {
                            self.waiting = None;
                        }
                        if self.output.is_empty() {
                            return Ok(self.waiting.is_some());
                        }
                    }
                    Pending::NextExit(exit) => {
                        let Some(code) = exit.get() else {
                            return Ok(true);
                        };
                        let body = json!({"StatusCode":code}).to_string();
                        if self.close {
                            self.output.extend_from_slice(body.as_bytes());
                        } else {
                            write!(self.output, "{:x}\r\n{body}\r\n0\r\n\r\n", body.len())?;
                        }
                        self.waiting = None;
                    }
                    _ => unreachable!(),
                }
                self.deadline = Instant::now() + IO_TIMEOUT;
            } else if Instant::now() >= self.deadline && !pending.attached() {
                return Ok(false);
            } else if events & libc::POLLOUT == 0 {
                return Ok(true);
            }
        } else if let Some(Pending::Restarted(status)) = &self.waiting {
            let Some(outcome) = status.get() else {
                return Ok(true);
            };
            self.waiting = None;
            self.respond(outcome.reply())?;
        } else if let Some(Pending::PrunedNetworks(items)) = &self.waiting {
            if items.iter().any(|(_, reply)| reply.borrow().is_none()) {
                return Ok(true);
            }
            let reply = networks::prune_result(items);
            self.waiting = None;
            self.respond(reply)?;
        } else if let Some(Pending::Saved(answer)) = &self.waiting {
            let Some(reply) = answer.take() else {
                return Ok(true);
            };
            self.waiting = None;
            self.respond(reply)?;
        } else if let Some(Pending::Stopped(status)) = &self.waiting {
            let Some(done) = status.get() else {
                return Ok(true);
            };
            self.waiting = None;
            self.respond(if done {
                Http(204, Value::Null)
            } else {
                error(500, "could not terminate container")
            })?;
        } else if let Some(Pending::Report(report)) = &self.waiting {
            let Some((code, body)) = report.take() else {
                return Ok(true);
            };
            self.waiting = None;
            self.respond(Http(code, body))?;
        } else if let Some(Pending::Job(exit)) = &self.waiting {
            let Some(code) = exit.get() else {
                return Ok(true);
            };
            self.waiting = None;
            self.respond(exited(code))?;
        } else if Instant::now() >= self.deadline {
            return Ok(false);
        } else if let Some(rest) = self.refused.as_mut().filter(|_| self.output.is_empty()) {
            // After both sides have finished sending, little can be left.
            if events & libc::POLLHUP == 0 && rest.pause().is_some() {
                return Ok(true);
            }
            // One read per turn, as for every other client.
            let more = match rest.discard(&self.stream) {
                Err(e) if retry(&e) => true,
                result => result?,
            };
            self.deadline = rest.deadline();
            return Ok(more);
        } else if self.output.is_empty() {
            if !std::mem::take(&mut self.buffered) {
                if events & libc::POLLIN == 0 {
                    return Ok(true);
                }
                let mut buf = [0; 8192];
                match self.stream.read(&mut buf) {
                    Ok(0) => return Ok(false),
                    Ok(n) => self.input.extend_from_slice(&buf[..n]),
                    Err(e) if retry(&e) => return Ok(true),
                    Err(e) => return Err(e),
                }
            }
            if let Some(found) = transfer::Transfers::find(&self.input) {
                if let Err(e) = state.transfer(base, &self.input, &self.stream, found) {
                    self.refuse();
                    self.respond(error(503, &format!("{e:#}")))?;
                    return Ok(true);
                }
                return Ok(false);
            }
            let reply = match parse(&self.input) {
                Ok(None) => return Ok(true),
                Ok(Some(mut r)) => {
                    // Reject overload before starting any exec process or
                    // switching protocols. Existing controls still work.
                    let path = unversioned(r.path).unwrap_or(r.path);
                    let (route, query) = path.split_once('?').unwrap_or((path, ""));
                    let mut target = files::route(r.method, route);
                    if let Some((id, crate::files::Operation::Logs)) = target {
                        let served = state
                            .serve_stored_logs(base, &self.stream, id, query)
                            .unwrap_or_else(|e| {
                                files::Logs::Refused(error(400, &format!("{e:#}")))
                            });
                        match served {
                            files::Logs::Helper => return Ok(false),
                            files::Logs::Server => target = None,
                            files::Logs::Refused(reply) => {
                                self.close = true;
                                self.respond(reply)?;
                                return Ok(true);
                            }
                        }
                    }
                    if let Some(target) = target {
                        let uploading = r.upload.is_some();
                        let body = r.upload.take().unwrap_or_default();
                        let reply = state
                            .serve_files(base, &self.stream, target, query, body)
                            .unwrap_or_else(|e| Some(error(400, &format!("{e:#}"))));
                        let Some(reply) = reply else {
                            return Ok(false);
                        };
                        self.close = true;
                        if uploading && !matches!(reply, Reply::Wait(_)) {
                            self.refuse();
                        }
                        self.respond(reply)?;
                        return Ok(true);
                    }
                    if waiters >= MAX_WITH_STOPS
                        && r.method == "POST"
                        && (route.ends_with("/stop")
                            || route.ends_with("/kill")
                            || route.ends_with("/restart"))
                    {
                        self.close = true;
                        self.respond(error(503, "too many pending stops"))?;
                        return Ok(true);
                    }
                    // Tickets are issued only for a first launch. Another
                    // client may already have run this exact ID to completion.
                    // Never reinterpret the queued request as a new attempt.
                    let stale_start = self
                        .ticket
                        .as_ref()
                        .and_then(|ticket| state.jobs.get(&ticket.id))
                        .is_some_and(|c| c.started.is_some());
                    let captured;
                    let target = if let Some(ticket) = self.ticket.take() {
                        // Resolve a queued name once. A subsequent rename
                        // must never redirect the request to a different job.
                        captured = format!("/containers/{}/start", ticket.id);
                        &captured
                    } else {
                        if state.standby.active()
                            && r.method == "POST"
                            && r.body.is_empty()
                            && !r.upgrade
                        {
                            if let Some(name) = path
                                .strip_prefix("/containers/")
                                .and_then(|p| p.strip_suffix("/start"))
                            {
                                let id = state.expand_id(name, true);
                                if let Some(c) = state.jobs.get(id.as_ref()) {
                                    if let Some(ticket) =
                                        state.standby.delay(c, &id, Instant::now())
                                    {
                                        self.ticket = Some(ticket);
                                        self.buffered = true;
                                        return Ok(true);
                                    }
                                }
                            }
                        }
                        r.path
                    };
                    let reply = if stale_start {
                        error(409, "container already started while queued")
                    } else if !allow_stream
                        && r.method == "POST"
                        && route.starts_with("/exec/")
                        && route.ends_with("/start")
                    {
                        self.close = true;
                        self.respond(error(503, "too many pending waits"))?;
                        return Ok(true);
                    } else {
                        state
                            .dispatch_http(base, r.method, target, r.body, r.upgrade)
                            .unwrap_or_else(|e| error(400, &e.to_string()))
                    };
                    // A legacy store can lack size records. Only that slow
                    // path needs a transfer worker to walk the layers.
                    if r.method == "GET"
                        && route.starts_with("/images/")
                        && route.ends_with("/json")
                    {
                        if let Http(200, rows) = &reply {
                            if images::needs_measurement(rows) {
                                if let Err(e) = state.transfers.start(
                                    base,
                                    &[],
                                    &self.stream,
                                    transfer::COMMAND,
                                    rows,
                                ) {
                                    self.refuse();
                                    self.respond(error(503, &format!("{e:#}")))?;
                                    return Ok(true);
                                }
                                return Ok(false);
                            }
                        }
                    }
                    // A wait, stop, exec check or failed start can also
                    // observe an exit. Free the name before the next request.
                    state.remove_exited(base);
                    self.close = r.close;
                    if !matches!(reply, Reply::Wait(Pending::Replay(_) | Pending::Later(_))) {
                        self.input.drain(..r.consumed);
                        self.buffered = !self.input.is_empty();
                    }
                    reply
                }
                Err(e) => {
                    self.refuse();
                    error(400, &e.to_string())
                }
            };
            self.respond(reply)?;
            if self.waiting.is_some() {
                return Ok(true);
            }
        } else if events & libc::POLLOUT == 0 {
            return Ok(true);
        }
        match self.stream.write(&self.output[self.written..]) {
            Ok(0) => return Ok(false),
            Ok(n) => self.written += n,
            Err(e) if retry(&e) => return Ok(true),
            Err(e) => return Err(e),
        }
        if self.written == self.output.len() {
            self.output.clear();
            self.written = 0;
            self.deadline = Instant::now() + IO_TIMEOUT;
            if self.refused.is_some() {
                self.stream.shutdown(std::net::Shutdown::Write)?;
                let rest = refusal::Rest::default();
                self.deadline = rest.deadline();
                self.refused = Some(rest);
                return Ok(true);
            }
            return Ok(!self.close || self.pending());
        }
        Ok(true)
    }
}

fn retry(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

fn pollfd(fd: i32, events: i16) -> libc::pollfd {
    libc::pollfd {
        fd,
        events,
        revents: 0,
    }
}

static STOP: AtomicBool = AtomicBool::new(false);
/// A second signal ends the time that containers have to stop.
static FORCE: AtomicBool = AtomicBool::new(false);
extern "C" fn shutdown(_: libc::c_int) {
    if STOP.swap(true, Ordering::Relaxed) {
        FORCE.store(true, Ordering::Relaxed);
    }
}

fn run_loop(base: &Path, listener: &UnixListener, state: &mut State) -> Result<()> {
    state.purges.recover(base);
    let mut refill = None;
    let mut clients: Vec<Client> = Vec::new();
    let mut fds = Vec::with_capacity(MAX_CLIENTS + 4 * 64 + 1);
    while !STOP.load(Ordering::Relaxed) {
        // Bound the idle tick for timeouts and signals just before poll.
        let mut timeout = if state.pulls.is_empty() && !state.purges.active() {
            500
        } else {
            20
        };
        let now = Instant::now();
        state.retirement.tick(now, &mut timeout);
        state.claim_cgroups(&mut timeout);
        state.wake_restarts(now, &mut timeout);
        reaper::collect(&mut timeout);
        state.files.tick(&mut timeout);
        state.note_created_files();
        for id in state.save_records(now, &mut timeout) {
            state.retry(&id);
            timeout = 0;
        }
        state.settle_records(now, &mut timeout);
        for files in state.standby.discarded.drain(..) {
            state.reclaimer.submit(files);
        }
        state.reclaimer.tick(now, &mut timeout);
        state.standby.tick(
            now,
            clients.iter().filter_map(|c| c.ticket.as_ref()),
            &mut timeout,
        );
        fds.clear();
        fds.push(pollfd(
            listener.as_raw_fd(),
            if clients.len() < MAX_CLIENTS {
                libc::POLLIN
            } else {
                0
            },
        ));
        let mut waiters = 0;
        for c in &clients {
            waiters += usize::from(c.pending());
            fds.push(pollfd(c.stream.as_raw_fd(), c.interest(&mut timeout)));
        }
        let first_child = fds.len();
        for client in &clients {
            if !client.input.is_empty() {
                if let Some(Pending::Logs(stream)) = &client.waiting {
                    stream.watch_input(&mut fds);
                }
            }
            if let Some(exec) = &client.attached {
                exec.watch(
                    &mut fds,
                    &mut timeout,
                    !client.input.is_empty(),
                    !client.output.is_empty(),
                );
            }
        }
        for record in state.execs.values_mut() {
            record.watch(&mut fds, &mut timeout);
        }
        let mut soon = Duration::MAX;
        for (id, c) in &mut state.jobs {
            c.explain_wait(id)?;
            if c.mount_pin.as_ref().is_some_and(cleanup::Pin::stale) {
                c.mount_pin = None;
            }
            if c.child.is_some() && c.exit.get().is_none() {
                if c.stopping.is_some() {
                    c.check_stop(&mut timeout);
                }
                if let Some(next) = c.check_pause(&mut fds, &mut timeout) {
                    soon = soon.min(next);
                }
                c.watch = ChildWatch::register(
                    &mut fds,
                    c.startup.as_ref(),
                    c.pidfd.as_ref(),
                    &mut timeout,
                    1,
                );
                c.logs.watch(&mut fds);
                c.watch_health(&mut fds, &mut timeout);
            }
        }
        fds.extend(state.records.watch());
        let first_bridge = fds.len();
        state.watch_bridges(&mut fds);
        let mut wait = state.standby.poll_timeout(timeout).min(soon);
        for client in &clients {
            // Some of these are due in less than a millisecond.
            if let Some(Pending::Later(when)) = &client.waiting {
                wait = wait.min(when.saturating_duration_since(Instant::now()));
            }
        }
        if let Some(next) = refill {
            wait = wait.min(next);
        }
        let interval = libc::timespec {
            tv_sec: wait.as_secs() as _,
            tv_nsec: wait.subsec_nanos() as _,
        };
        // SAFETY: the single owner keeps the interval and descriptors live.
        let happened = unsafe {
            libc::ppoll(
                fds.as_mut_ptr(),
                fds.len() as _,
                &interval,
                std::ptr::null(),
            )
        };
        if happened < 0 {
            let e = io::Error::last_os_error();
            if retry(&e) {
                continue;
            }
            return Err(e.into());
        }
        if STOP.load(Ordering::Relaxed) {
            break;
        }
        state.transfers.reap();
        state.purges.poll(base);
        if !state.pulls.is_empty() {
            let now = Instant::now();
            state.pulls.retain(|tag, pull| pull.running(tag, now));
        }
        for record in state.execs.values_mut() {
            record.reap_ready(&fds)?;
        }
        for c in state.jobs.values_mut() {
            if c.child.is_some() && c.exit.get().is_none() {
                if c.watch.should_reap(&fds) && c.reap(false)?.is_some() {
                    // reap already drained the final output and closed the ack.
                    continue;
                }
                if c.watch.startup_ready(&fds) {
                    c.refresh_startup()?;
                }
                if let Some(ports) = &mut c.ports {
                    if let Err(e) = ports.check() {
                        c.relay_failed(e)?;
                        continue;
                    }
                }
                c.logs.drain(Some(&fds));
                c.check_health()?;
            }
        }
        state.check_bridges(&fds[first_bridge..])?;
        state.remove_exited(base);
        let mut events = fds[1..first_child].iter();
        clients.retain_mut(|c| {
            let event = events.next().unwrap();
            let was_waiting = c.pending();
            let keep = c
                .advance(base, state, event.revents, waiters)
                .unwrap_or(false);
            if !keep {
                if let Some(record) = c.attached.as_ref().and_then(|a| state.execs.get_mut(&a.id)) {
                    // A disconnected reader cannot leave a blocked producer.
                    let _ = record.reap(true);
                }
            }
            if was_waiting {
                waiters -= usize::from(!keep || !c.pending());
            } else if keep && c.pending() {
                if waiters >= MAX_WAITERS
                    && !matches!(
                        c.waiting,
                        Some(
                            Pending::Stopped(_)
                                | Pending::Restarted(_)
                                | Pending::Report(_)
                                | Pending::Saved(_)
                                | Pending::PrunedNetworks(_)
                        )
                    )
                {
                    c.waiting = None;
                    // Wait and live log headers are staged, never written, on the
                    // dispatch turn. Replace it with the overload response.
                    c.output.clear();
                    c.close = true;
                    return c.respond(error(503, "too many pending waits")).is_ok();
                }
                waiters += 1;
            }
            keep
        });
        if fds[0].revents & libc::POLLIN != 0 {
            while clients.len() < MAX_CLIENTS {
                match listener.accept() {
                    Ok((socket, _)) => clients.push(Client::new(socket)?),
                    Err(e) if retry(&e) => break,
                    Err(e) if e.kind() == io::ErrorKind::ConnectionAborted => continue,
                    Err(e) if state.recover_pressure(&e) => continue,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        state.purges.start_queued(base);
        // Dispatch and write replies before optional speculative clones.
        state.standby.refill(state.jobs.values());
        refill = crate::limits::spare::refill(happened == 0);
    }
    shutdown::refuse(listener);
    // Nobody can hold up a container by not reading its output.
    drop(clients);
    if let Err(error) = state.stop_containers() {
        eprintln!("bolt: stopping containers: {error:#}");
    }
    Ok(())
}

pub fn serve(base: &Path, socket: &Path, options: impl Iterator<Item = OsString>) -> Result<()> {
    ensure!(
        socket.is_absolute(),
        "provide an absolute socket path in a private directory"
    );
    // SAFETY: process-wide settings in the dedicated single-threaded daemon.
    // The handler only sets atomic flags. exec resets both dispositions.
    unsafe {
        libc::umask(0o077);
        // Noninteractive jobs must never inherit a caller's terminal or
        // consume data from a pipe used to launch the daemon.
        let null = fs::File::open("/dev/null")?;
        if libc::dup2(null.as_raw_fd(), 0) < 0 {
            return Err(io::Error::last_os_error().into());
        }
        for sig in [libc::SIGTERM, libc::SIGINT] {
            if libc::signal(sig, shutdown as *const () as libc::sighandler_t) == libc::SIG_ERR {
                return Err(io::Error::last_os_error().into());
            }
        }
    }
    let options = ports::options(options)?;
    reaper::enable();
    let (shares, standby) = mounts::Shares::parse(base, socket, options)?;
    runtime::identity::enter(base)?;
    if let Some(reason) = runtime::identity::limitation() {
        eprintln!("bolt: only the root user can run in containers: {reason}");
    }
    let mut state = State {
        records: records::Records::open(base)?,
        shares,
        ..State::default()
    };
    state.standby.disabled = !standby;
    let (listener, bound) = if state.shares.exposes_proxy() {
        crate::supervisor::guest_listener(socket)?
    } else {
        crate::supervisor::private_listener(socket)?
    };
    let result = (|| {
        listener.set_nonblocking(true)?;
        crate::limits::spare::enable();
        state.restore(base)?;
        run_loop(base, &listener, &mut state)
    })();
    // Dropping the state afterwards reaps every other child.
    state.close();
    crate::limits::spare::discard();
    // Do not remove a replacement socket if the original was moved or unlinked.
    if fs::symlink_metadata(socket).is_ok_and(|m| (m.dev(), m.ino()) == (bound.dev(), bound.ino()))
    {
        fs::remove_file(socket)?;
    }
    result
}

/// Entry points for the fuzz tests. True if the request was accepted.
#[cfg(test)]
pub(crate) fn fuzz_operation(base: &Path, method: &str, url: &str, body: &[u8]) -> bool {
    let mut state = State::default();
    matches!(
        state.dispatch(base, method, url, body),
        Ok(Http(200..=299, _))
    )
}

#[cfg(test)]
pub(crate) fn fuzz_create(body: &[u8]) {
    let _ = parse_create(body);
}

#[cfg(test)]
pub(crate) fn fuzz_frame(input: &[u8]) {
    if let Ok(Some(request)) = parse(input) {
        assert!(request.consumed <= input.len());
        assert!(request.body.len() <= request.consumed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_shadow_current_or_future_ids() -> Result<()> {
        for len in [12, 13, 63, 64] {
            assert!(requested_name(&format!("name={}", "a".repeat(len))).is_err());
        }
        assert!(requested_name("name=%2Fbolt-%30abc1234def0").is_err());
        for name in ["abcdef12345", "bolt-abcdef12345", "bolt-abcdef1234567"] {
            assert_eq!(&*requested_name(&format!("name={name}"))?, name);
        }
        // The daemon emits lowercase IDs. A 64-byte custom name still
        // needs exact lookup when it contains other characters.
        let custom = "B".repeat(64);
        assert_eq!(&*requested_name(&format!("name={custom}"))?, custom);
        Ok(())
    }

    #[test]
    fn ambiguous_prefixes_are_never_used_for_control() -> Result<()> {
        let base = std::env::temp_dir().join(format!("bolt-alias-test-{}", std::process::id()));
        fs::create_dir(&base)?;
        let digest = "b".repeat(64);
        fs::create_dir_all(base.join("images").join(&digest))?;
        fs::create_dir(base.join("tags"))?;
        fs::write(base.join("tags/demo"), digest)?;
        let mut state = State::default();
        let job = br#"{"Image":"demo","Cmd":["true"],"HostConfig":{"NetworkMode":"none"}}"#;
        // Force the first 12 characters to collide, without relying on timing.
        let prefix = "123456789abc";
        for suffix in ["0", "1"] {
            let Http(201, created) = state.dispatch(&base, "POST", "/containers/create", job)?
            else {
                panic!("expected a new record");
            };
            let record = state.jobs.remove(created["Id"].as_str().unwrap()).unwrap();
            state
                .jobs
                .insert(format!("{prefix}{}", suffix.repeat(52)), record);
        }
        fs::remove_dir_all(&base)?;
        for name in [prefix.to_owned(), format!("bolt-{prefix}")] {
            let path = format!("/containers/{name}");
            assert!(matches!(
                state.dispatch(&base, "GET", &format!("{path}/json"), &[])?,
                Http(404, _)
            ));
            assert!(matches!(
                state.dispatch(&base, "DELETE", &path, &[])?,
                Http(404, _)
            ));
        }
        assert_eq!(state.jobs.len(), 2);
        let id = format!("{prefix}{}", "0".repeat(52));
        let name = "Z".repeat(64);
        let rename = format!("/containers/{id}/rename?name={name}");
        assert!(matches!(
            state.dispatch(&base, "POST", &rename, &[])?,
            Http(204, _)
        ));
        assert_eq!(state.expand_id(&name, false), id);
        // Only the remaining unnamed record owns the generated name now.
        let generated = format!("/containers/bolt-{prefix}");
        assert!(matches!(
            state.dispatch(&base, "DELETE", &generated, &[])?,
            Http(204, _)
        ));
        assert_eq!(state.expand_id(prefix, true), id);
        assert!(matches!(
            state.dispatch(
                &base,
                "DELETE",
                &format!("/containers/{}", &prefix[..11]),
                &[]
            )?,
            Http(404, _)
        ));
        assert!(matches!(
            state.dispatch(&base, "DELETE", &format!("/containers/{prefix}"), &[])?,
            Http(204, _)
        ));
        assert!(state.jobs.is_empty());
        assert!(matches!(state.expand_id(&id, false), Cow::Borrowed(_)));
        Ok(())
    }

    #[test]
    fn parse_partial_frames_and_consume_only_one_request() -> Result<()> {
        let first = "POST /containers/create HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}";
        for end in 0..first.len() {
            assert!(parse(&first.as_bytes()[..end])?.is_none());
        }
        let second = "GET /version HTTP/1.1\r\nConnection: keep-alive, Close\r\n\r\n";
        let data = format!("{first}{second}");
        let r = parse(data.as_bytes())?.unwrap();
        assert_eq!(r.body, b"{}");
        assert!(!r.close);
        assert_eq!(r.consumed, first.len());
        assert!(parse(&data.as_bytes()[r.consumed..])?.unwrap().close);
        Ok(())
    }

    #[test]
    fn reject_ambiguous_or_oversized_frames() {
        for fields in [
            "Content-Length: 1\r\ncontent-length: 1",
            "Content-Length: +1",
            "Transfer-Encoding: chunked",
            "Connection: Upgrade\r\nUpgrade: h2c",
            "Content-Length: 65537",
            &format!("X-Large: {}", "a".repeat(MAX_HEADER)),
        ] {
            let request = format!("POST /containers/create HTTP/1.1\r\n{fields}\r\n\r\n");
            assert!(parse(request.as_bytes()).is_err(), "{fields}");
        }
    }

    #[test]
    fn waiters_are_exempt_from_idle_timeouts() -> Result<()> {
        let (local, _peer) = UnixStream::pair()?;
        let mut client = Client::new(local)?;
        let mut state = State::default();
        let path = Path::new("/");
        client.deadline = Instant::now();
        assert!(!client.advance(path, &mut state, 0, 0)?);
        let exit = Exit::default();
        client.respond(Reply::Wait(Pending::Job(exit.clone())))?;
        assert!(client.advance(path, &mut state, 0, 0)?);
        exit.set(Some(42));
        let mut timeout = 100;
        client.interest(&mut timeout);
        assert_eq!(timeout, 0);
        assert!(client.advance(path, &mut state, 0, 0)?);
        assert!(client.waiting.is_none());
        Ok(())
    }

    #[test]
    fn only_ack_close_completes_startup_and_only_own_exit_triggers_reap() -> Result<()> {
        let (ack, writer) = logs::output_pipe()?;
        let mut startup = crate::supervisor::Startup::new(ack);
        let mut writer = fs::File::from(writer);
        // Two pipe readers stand in for two independently pollable pidfds.
        let (first, _hold) = logs::output_pipe()?;
        let (second, signal) = logs::output_pipe()?;
        let (first, second) = (OwnedFd::from(first), OwnedFd::from(second));
        let mut signal = fs::File::from(signal);
        let mut fds = Vec::new();
        let mut timeout = 500;
        let a = ChildWatch::register(&mut fds, Some(&startup), Some(&first), &mut timeout, 1);
        let b = ChildWatch::register(&mut fds, None, Some(&second), &mut timeout, 1);
        assert_eq!(timeout, 500);
        writer.write_all(b"R")?;
        // SAFETY: the file descriptors and the poll array are live throughout.
        let poll = |fds: &mut [libc::pollfd], ms| unsafe {
            libc::poll(fds.as_mut_ptr(), fds.len() as _, ms)
        };
        assert_eq!(poll(&mut fds, 0), 0);
        drop(writer);
        assert_eq!(poll(&mut fds, 1000), 1);
        assert!(a.startup_ready(&fds));
        assert!(startup.executed()?);
        assert!(!a.should_reap(&fds) && !b.should_reap(&fds));
        signal.write_all(b"X")?;
        assert_eq!(poll(&mut fds, 0), 2);
        assert!(!a.should_reap(&fds) && b.should_reap(&fds));
        let fallback = ChildWatch::register(&mut fds, None, None, &mut timeout, 1);
        assert!(fallback.should_reap(&fds));
        assert_eq!(timeout, 1);
        Ok(())
    }

    #[test]
    fn failed_exec_is_detected_even_if_both_bytes_arrive_before_poll() -> Result<()> {
        let (mut gate, ack) = crate::pool::Gate::immediate()?;
        let mut startup = crate::supervisor::Startup::new(ack);
        let mut fds = Vec::new();
        let mut timeout = 500;
        let watch = ChildWatch::register(&mut fds, Some(&startup), None, &mut timeout, 5);
        assert_eq!(timeout, 5);
        gate.park()?;
        gate.failed();
        drop(gate);
        // SAFETY: the registered pipe and descriptor array are still live.
        assert_eq!(
            unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, 0) },
            1
        );
        assert!(watch.startup_ready(&fds));
        assert!(startup.executed().is_err());
        Ok(())
    }

    #[test]
    fn a_refused_upload_becomes_slow_and_has_a_limit_in_time() -> Result<()> {
        for silent in [false, true] {
            let (local, mut peer) = UnixStream::pair()?;
            let mut client = Client::new(local)?;
            let mut state = State::default();
            let mut turn = |client: &mut Client, events| {
                client.advance(Path::new("/"), &mut state, events, MAX_WAITERS)
            };
            write!(
                peer,
                "POST /containers/create?name=demo HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"
            )?;
            assert!(turn(&mut client, libc::POLLIN)?);
            // The answer is complete before anything is thrown away.
            let mut answer = String::new();
            peer.read_to_string(&mut answer)?;
            assert!(answer.starts_with("HTTP/1.1 400 ") && answer.ends_with('}'));
            if silent {
                assert!(turn(&mut client, 0)?);
                client.deadline = Instant::now();
                assert!(!turn(&mut client, 0)?);
                continue;
            }
            let mut sent = 0;
            let paused = |client: &Client| client.refused.as_ref().unwrap().pause().is_some();
            while !paused(&client) {
                peer.write_all(&[0; 8192])?;
                sent += 8192;
                assert!(turn(&mut client, libc::POLLIN)?);
                assert!(sent < 5 << 20, "never slow");
            }
            assert!(sent >= 4 << 20, "{sent}");
            // The rest stays in the connection, and poll does not report it.
            let mut timeout = 500;
            if client.interest(&mut timeout) == 0 {
                assert!(timeout <= 15, "{timeout}");
            }
            client.deadline = Instant::now();
            assert!(!turn(&mut client, libc::POLLIN)?);
        }
        Ok(())
    }

    #[test]
    fn overload_rejects_exec_before_switching_protocols() -> Result<()> {
        for suffix in ["/start", "/start?"] {
            let (local, mut peer) = UnixStream::pair()?;
            let mut client = Client::new(local)?;
            let mut state = State::default();
            let upgrade = if suffix.ends_with('?') {
                ""
            } else {
                "Connection: Upgrade\r\nUpgrade: tcp\r\n"
            };
            write!(
                peer,
                "POST /v1.44/exec/id{suffix} HTTP/1.1\r\n{upgrade}Content-Length: 2\r\n\r\n{{}}"
            )?;
            assert!(client.advance(Path::new("/"), &mut state, libc::POLLIN, MAX_WAITERS)?);
            assert!(client.output.starts_with(b"HTTP/1.1 503 "));
            assert!(!client.pending());
        }
        Ok(())
    }

    #[test]
    fn malformed_requests_are_rejected_before_image_lookup() {
        let mut state = State::default();
        for (field, value, message) in [
            ("Cmd", json!("shell"), "Cmd must be an array"),
            ("Cmd", json!([null]), "must be strings"),
            ("Cmd", json!([""]), "empty executable"),
            ("Cmd", json!(["echo", "a\0b"]), "NUL"),
            ("Entrypoint", json!("echo"), "Entrypoint must be an array"),
            ("Entrypoint", json!([0]), "must be strings"),
            ("Entrypoint", json!(["echo", "a\0b"]), "NUL"),
            ("Entrypoint", json!(["", "arg"]), "empty entrypoint"),
            ("Entrypoint", json!([""]), "requires a command"),
        ] {
            let mut body = json!({"Image":"demo","HostConfig":{"NetworkMode":"none"}});
            body[field] = value;
            let e = state
                .dispatch(
                    Path::new("/no_bolt_store"),
                    "POST",
                    "/containers/create",
                    body.to_string().as_bytes(),
                )
                .unwrap_err();
            assert!(e.to_string().contains(message), "{body}: {e}");
        }
        assert!(state.jobs.is_empty());
    }

    #[test]
    fn api_versions_are_a_range() {
        for (path, expected) in [
            ("/_ping", "/_ping"),
            ("/v1.44/_ping", "/_ping"),
            ("/v1.24/containers/json?all=1", "/containers/json?all=1"),
            ("/volumes/v1.2", "/volumes/v1.2"),
            ("/version", "/version"),
        ] {
            assert_eq!(unversioned(path).unwrap(), expected);
        }
        for (path, problem) in [
            ("/v1.23/info", "too old"),
            ("/v1.45/info", "too new"),
            ("/v2.0/info", "invalid"),
            ("/v1/info", "invalid"),
        ] {
            let error = unversioned(path).unwrap_err().to_string();
            assert!(error.contains(problem), "{error}");
        }
    }

    #[test]
    fn host_config_maps_exactly_to_runtime_limits() -> Result<()> {
        let body = json!({
            "Image":"demo", "Cmd":["/bin/true"],
            "HostConfig":{
                "NetworkMode":"none", "ReadonlyRootfs":true,
                "Memory":67_108_864, "PidsLimit":8, "NanoCpus":375_000_000
            }
        });
        let (_, job, _) = parse_create(body.to_string().as_bytes())?;
        assert!(job.read_only);
        let limits = &job.limits;
        assert_eq!(
            (limits.memory, limits.pids, limits.cpu_quota),
            (Some(64 << 20), Some(8), Some(37_500))
        );
        Ok(())
    }

    #[test]
    fn reject_bad_limits_before_resolving_an_image() {
        let mut state = State::default();
        for (key, val) in [
            ("ReadonlyRootfs", json!("true")),
            ("AutoRemove", json!(1)),
            ("Memory", json!(1_048_575)),
            ("MemorySwap", json!(1 << 20)),
            ("CpusetCpus", json!("all")),
            ("CpuShares", json!(1)),
            ("ShmSize", json!(-1)),
            ("Ulimits", json!([{"Name":"none","Soft":1,"Hard":1}])),
            ("Ulimits", json!([{"Name":"core","Soft":1}])),
            ("Memory", json!(1_u64 << 63)),
            ("NanoCpus", json!(9_990_000)),
            ("NanoCpus", json!(10_000_001)),
            ("NanoCpus", json!(100_000_000_010_000_u64)),
            ("PidsLimit", json!(-2)),
            ("PidsLimit", json!(2_147_483_648_u64)),
            ("PidsLimit", json!(1.5)),
        ] {
            let mut body = json!({
                "Image":"demo", "Cmd":["/bin/true"], "HostConfig":{"NetworkMode":"none"}
            });
            body["HostConfig"][key] = val;
            assert!(
                state
                    .dispatch(
                        Path::new("/no_bolt_store"),
                        "POST",
                        "/containers/create",
                        body.to_string().as_bytes()
                    )
                    .is_err(),
                "{body}"
            );
        }
        assert!(state.jobs.is_empty());
    }

    #[test]
    fn distinguish_missing_images_from_broken_tags() -> Result<()> {
        let base = std::env::temp_dir().join(format!("bolt-api-test-{}", std::process::id()));
        fs::create_dir(&base)?;
        let mut state = State::default();
        let endpoint = "/images/demo/json";
        let missing = state.dispatch(&base, "GET", endpoint, &[])?;
        fs::create_dir(base.join("tags"))?;
        fs::write(base.join("tags/demo"), "invalid digest")?;
        let broken = state.dispatch(&base, "GET", endpoint, &[])?;
        fs::remove_dir_all(&base)?;
        assert!(matches!(missing, Http(404, _)));
        assert!(matches!(broken, Http(500, _)));
        Ok(())
    }

    #[test]
    fn subset_rejects_unsupported_settings() {
        let mut state = State::default();
        let base = Path::new("/no_bolt_store");
        for body in [
            r#"{"HostConfig":{"NetworkMode":"ns:/proc/1/ns/net"}}"#,
            r#"{"HostConfig":{"NetworkMode":"none","IpcMode":"host"}}"#,
        ] {
            let e = state
                .dispatch(base, "POST", "/v1.44/containers/create", body.as_bytes())
                .unwrap_err();
            assert!(e.to_string().contains("HostConfig"));
        }
        assert!(matches!(
            state.dispatch(base, "GET", "/version", &[]).unwrap(),
            Http(200, v) if v["Platform"]["Name"] == "Bolt" && v["Version"] == ENGINE
                && v["BoltVersion"] == env!("CARGO_PKG_VERSION") && v["GoVersion"] == ""
        ));
        assert!(matches!(
            state
                .dispatch(base, "POST", "/v1.44/containers/missing/start", &[])
                .unwrap(),
            Http(404, _)
        ));
    }
}

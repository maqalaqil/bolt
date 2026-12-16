//! Bring a project to its declared state. Services start as soon as their
//! dependencies allow, each on its own thread. A project that already matches
//! costs one request.
use super::{
    container::{Names, Peer, Request, Upload},
    engine::{encode, Engine},
    plan::{Dependency, Environments},
    state::{self, Container, HASH, IMAGE, NUMBER, ONEOFF, PROJECT, SERVICE},
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};
use yaml_serde::Mapping;

pub(super) const POLL: Duration = Duration::from_millis(10);

pub(super) struct Service<'a> {
    pub definition: &'a Mapping,
    pub depends_on: &'a BTreeMap<String, Dependency>,
    pub image: String,
    /// The image's ID, to notice a newer image under the same name.
    pub image_id: String,
    pub replicas: u32,
    /// Seconds between the stop signal and a kill.
    pub grace: Option<u32>,
}

#[derive(Default)]
pub(super) struct Choices {
    pub force: bool,
    pub keep: bool,
    pub start: bool,
    pub fresh_volumes: bool,
    pub grace: Option<u32>,
}

pub(super) struct Stack<'a> {
    pub base: &'a Path,
    pub names: Names<'a>,
    pub services: BTreeMap<&'a str, Service<'a>>,
    pub environments: &'a Environments,
    /// Labels that every container of the project gets.
    pub labels: BTreeMap<String, String>,
    pub choices: Choices,
}

#[derive(Clone, Debug)]
enum Phase {
    Waiting,
    Started(Vec<String>),
    Failed,
}

struct Progress {
    phases: Mutex<BTreeMap<String, Phase>>,
    /// Services with a container that took the place of another.
    replaced: Mutex<BTreeSet<String>>,
    changed: Condvar,
}

impl Progress {
    fn set(&self, service: &str, phase: Phase) {
        let mut phases = self.phases.lock().expect("no panics hold this lock");
        phases.insert(service.to_owned(), phase);
        self.changed.notify_all();
    }

    fn replace(&self, service: &str) {
        let mut replaced = self.replaced.lock().expect("no panics hold this lock");
        replaced.insert(service.to_owned());
    }

    /// Only complete for services that have started.
    fn was_replaced(&self, service: &str) -> bool {
        let replaced = self.replaced.lock().expect("no panics hold this lock");
        replaced.contains(service)
    }

    /// Container IDs of a dependency once its containers have started.
    fn started(&self, service: &str) -> Result<Vec<String>> {
        let mut phases = self.phases.lock().expect("no panics hold this lock");
        loop {
            match phases.get(service) {
                Some(Phase::Started(ids)) => return Ok(ids.clone()),
                Some(Phase::Waiting) => {
                    phases = self.changed.wait(phases).expect("no panics hold this lock");
                }
                _ => bail!(Skipped),
            }
        }
    }
}

/// What all replicas of a service have in common.
struct Goal<'a> {
    service: &'a str,
    hash: &'a str,
    /// A dependency with `restart: true` has new containers.
    restart: bool,
    peers: &'a (dyn Fn(&str) -> Result<String> + Sync),
    progress: &'a Progress,
}

/// A service that did not start because of a dependency. The dependency
/// reports the reason.
#[derive(Debug)]
struct Skipped;

impl std::fmt::Display for Skipped {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a dependency failed")
    }
}

impl std::error::Error for Skipped {}

fn say(name: &str, action: &str) {
    eprintln!(" Container {name}  {action}");
}

impl Stack<'_> {
    /// Create, replace, start and remove containers until each service runs
    /// as declared. Returns the containers by service.
    pub fn converge(&self, existing: &[Container]) -> Result<BTreeMap<String, Vec<String>>> {
        let progress = Progress {
            phases: Mutex::new(
                self.services
                    .keys()
                    .map(|name| ((*name).to_owned(), Phase::Waiting))
                    .collect(),
            ),
            replaced: Mutex::default(),
            changed: Condvar::new(),
        };
        let results: Vec<Result<()>> = thread::scope(|scope| {
            let threads: Vec<_> = self
                .services
                .keys()
                .map(|name| {
                    let progress = &progress;
                    scope.spawn(move || {
                        let result = self.service(name, existing, progress);
                        let phase = match &result {
                            Ok(ids) => Phase::Started(ids.clone()),
                            Err(_) => Phase::Failed,
                        };
                        progress.set(name, phase);
                        result
                            .map(|_| ())
                            .with_context(|| format!("service {name}"))
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| {
                    thread
                        .join()
                        .unwrap_or_else(|_| Err(anyhow!("a worker thread failed")))
                })
                .collect()
        });
        let mut skipped = None;
        for error in results.into_iter().filter_map(Result::err) {
            if !error.is::<Skipped>() && error.downcast_ref::<Skipped>().is_none() {
                return Err(error);
            }
            skipped = Some(error);
        }
        if let Some(error) = skipped {
            return Err(error);
        }
        let phases = progress
            .phases
            .into_inner()
            .expect("no panics hold this lock");
        Ok(phases
            .into_iter()
            .filter_map(|(name, phase)| match phase {
                Phase::Started(ids) => Some((name, ids)),
                _ => None,
            })
            .collect())
    }

    fn service(
        &self,
        name: &str,
        existing: &[Container],
        progress: &Progress,
    ) -> Result<Vec<String>> {
        let service = &self.services[name];
        let mut engine = Engine::new(self.base);
        for (peer, dependency) in service.depends_on {
            if !self.services.contains_key(&peer[..]) {
                continue;
            }
            let ids = progress.started(peer)?;
            if self.choices.start {
                wait_for(&mut engine, peer, &ids, &dependency.condition)?;
            }
        }
        let mut current: Vec<&Container> = existing
            .iter()
            .filter(|c| c.service() == name && !c.oneoff())
            .collect();
        let wanted = service.replicas as usize;
        for extra in current.drain(wanted.min(current.len())..) {
            say(&extra.name, "Removing");
            state::stop(&mut engine, &extra.id, self.grace(service))?;
            state::remove(&mut engine, &extra.id, true)?;
        }
        let peers = |peer: &str| -> Result<String> {
            let ids = progress.started(peer)?;
            ids.into_iter()
                .next()
                .with_context(|| format!("service {peer} has no container"))
        };
        let template = self.request(name, "\0", &peers)?;
        for warning in &template.warnings {
            eprintln!("bolt: warning: service {name}: {warning}");
        }
        // The template has no name, so a new `container_name` counts here.
        let hash = match service.definition.get("container_name") {
            Some(name) => format!(
                "{:x}",
                Sha256::digest(format!("{}{name:?}", fingerprint(&template)))
            ),
            None => fingerprint(&template),
        };
        // Checked after all dependencies have started.
        let restart = service
            .depends_on
            .iter()
            .any(|(peer, dependency)| dependency.restart && progress.was_replaced(peer));
        let goal = Goal {
            service: name,
            hash: &hash,
            restart,
            peers: &peers,
            progress,
        };
        let mut free = (1..).filter(|n| !current.iter().any(|c| c.number() == *n));
        let numbers: Vec<u32> = current
            .iter()
            .map(|c| c.number())
            .chain(free.by_ref().take(wanted.saturating_sub(current.len())))
            .collect();
        let replicas = numbers
            .iter()
            .enumerate()
            .map(|(index, number)| (*number, current.get(index).copied()));
        let replicas: Vec<_> = replicas.collect();
        // Replicas do not depend on each other.
        thread::scope(|scope| {
            let mut threads = Vec::new();
            for (number, old) in replicas.iter().skip(1) {
                let goal = &goal;
                threads.push(scope.spawn(move || {
                    let mut engine = Engine::new(self.base);
                    self.replica(&mut engine, goal, *number, *old)
                }));
            }
            let mut ids = Vec::new();
            if let Some((number, old)) = replicas.first() {
                ids.push(self.replica(&mut engine, &goal, *number, *old)?);
            }
            for thread in threads {
                ids.push(
                    thread
                        .join()
                        .unwrap_or_else(|_| Err(anyhow!("a worker thread failed")))?,
                );
            }
            Ok(ids)
        })
    }

    fn grace(&self, service: &Service) -> Option<u32> {
        self.choices.grace.or(service.grace)
    }

    fn request(
        &self,
        service: &str,
        name: &str,
        peers: &dyn Fn(&str) -> Result<String>,
    ) -> Result<Request> {
        let definition = &self.services[service];
        let mut request = Request::new(
            service,
            name,
            definition.definition,
            &self.environments[service],
            &self.names,
        )?;
        request.body["Image"] = definition.image.clone().into();
        for (kind, peer) in std::mem::take(&mut request.peers) {
            let (peer, mode) = match (kind, peer.split_once(':')) {
                (Peer::Volumes, Some((peer, mode))) => (peer.to_owned(), Some(mode.to_owned())),
                _ => (peer, None),
            };
            let id = peers(&peer)?;
            let host = &mut request.body["HostConfig"];
            match kind {
                Peer::Network => host["NetworkMode"] = format!("container:{id}").into(),
                Peer::Ipc => host["IpcMode"] = format!("container:{id}").into(),
                Peer::Pid => host["PidMode"] = format!("container:{id}").into(),
                Peer::Volumes => {
                    let mut sources = host["VolumesFrom"].as_array().cloned().unwrap_or_default();
                    let mode = mode.map(|mode| format!(":{mode}")).unwrap_or_default();
                    sources.push(format!("{id}{mode}").into());
                    host["VolumesFrom"] = sources.into();
                }
            }
        }
        Ok(request)
    }

    fn name(&self, service: &str, number: u32) -> String {
        let definition = self.services[service].definition;
        match definition.get("container_name").and_then(|v| v.as_str()) {
            Some(name) => name.to_owned(),
            None => format!("{}-{service}-{number}", self.names.project),
        }
    }

    /// One container of a service, as declared and started.
    fn replica(
        &self,
        engine: &mut Engine,
        goal: &Goal,
        number: u32,
        old: Option<&Container>,
    ) -> Result<String> {
        let service = goal.service;
        let definition = &self.services[service];
        let name = self.name(service, number);
        if let Some(old) = old {
            let same = old.label(HASH) == goal.hash && old.label(IMAGE) == definition.image_id;
            if self.choices.keep || (same && !self.choices.force) {
                return self.keep(engine, goal, old, &name);
            }
        }
        let mut request = self.request(service, &name, goal.peers)?;
        let own = [(NUMBER, number.to_string()), (ONEOFF, "False".into())];
        let Some(old) = old else {
            let id = self.create(engine, service, &name, goal.hash, &own, request)?;
            self.begin(engine, service, &id, &name)?;
            return Ok(id);
        };
        say(&old.name, "Recreating");
        if !self.choices.fresh_volumes {
            keep_volumes(&state::inspect(engine, &old.id)?, &mut request.body);
        }
        // The old container keeps running if the new one cannot be created.
        let first = old.id.get(..12).unwrap_or(&old.id);
        let interim = format!("{first}_{name}");
        let id = self.create(engine, service, &interim, goal.hash, &own, request)?;
        let swap = (|| {
            state::stop(engine, &old.id, self.grace(definition))?;
            state::remove(engine, &old.id, self.choices.fresh_volumes)
        })();
        if let Err(error) = swap {
            if let Err(e) = state::remove(engine, &id, false) {
                eprintln!("bolt: warning: {interim} is left over: {e:#}");
            }
            return Err(error);
        }
        state::rename(engine, &id, &name)?;
        goal.progress.replace(service);
        self.begin(engine, service, &id, &name)?;
        Ok(id)
    }

    /// A container that already matches, started if it is not running.
    fn keep(
        &self,
        engine: &mut Engine,
        goal: &Goal,
        old: &Container,
        name: &str,
    ) -> Result<String> {
        // An earlier `up` ended before it could give the container its name.
        let interim = old.name.strip_suffix(name);
        if interim.is_some_and(|rest| rest.len() == 13 && rest.ends_with('_')) {
            state::rename(engine, &old.id, name)?;
        }
        if self.choices.start && old.running() && goal.restart {
            state::stop(engine, &old.id, self.grace(&self.services[goal.service]))?;
            self.start(engine, goal.service, &old.id, name)?;
        } else if self.choices.start && !old.running() {
            self.start(engine, goal.service, &old.id, name)?;
        }
        Ok(old.id.clone())
    }

    fn begin(&self, engine: &mut Engine, service: &str, id: &str, name: &str) -> Result<()> {
        if self.choices.start {
            return self.start(engine, service, id, name);
        }
        say(name, "Created");
        Ok(())
    }

    /// Create one container with the labels that tie it to the project.
    fn create(
        &self,
        engine: &mut Engine,
        service: &str,
        name: &str,
        hash: &str,
        own: &[(&str, String)],
        mut request: Request,
    ) -> Result<String> {
        let definition = &self.services[service];
        let labels = request.body["Labels"].as_object_mut();
        let mut labels = labels.map(std::mem::take).unwrap_or_default();
        labels.extend(self.labels.iter().map(|(k, v)| (k.clone(), json!(v))));
        let dependencies: Vec<String> = definition
            .depends_on
            .iter()
            .map(|(peer, d)| format!("{peer}:{}:{}", d.condition, d.restart))
            .collect();
        for (key, value) in [
            (SERVICE, service.to_owned()),
            (PROJECT, self.names.project.to_owned()),
            (HASH, hash.to_owned()),
            (IMAGE, definition.image_id.clone()),
            ("com.docker.compose.depends_on", dependencies.join(",")),
        ]
        .iter()
        .chain(own)
        {
            labels.insert((*key).into(), value.clone().into());
        }
        request.body["Labels"] = labels.into();
        let platform = request.platform.as_ref();
        let platform = platform.map(|p| format!("&platform={}", encode(p)));
        let path = format!(
            "/containers/create?name={}{}",
            encode(name),
            platform.unwrap_or_default()
        );
        let created = engine.create(self.base, &path, &mut request.body)?;
        for warning in created["Warnings"].as_array().into_iter().flatten() {
            if let Some(text) = warning.as_str().filter(|text| !text.is_empty()) {
                eprintln!("bolt: warning: {name}: {text}");
            }
        }
        let id = created["Id"]
            .as_str()
            .context("the engine returned no container ID")?
            .to_owned();
        if !request.uploads.is_empty() {
            let archive = pack(&request.uploads)?;
            engine
                .put(&format!("/containers/{id}/archive?path=/"), &archive)
                .context("writing secrets and configs")?;
        }
        Ok(id)
    }

    /// A single container for `run`, next to those of the service.
    pub fn one_off(
        &self,
        service: &str,
        name: &str,
        started: &BTreeMap<String, Vec<String>>,
        change: impl FnOnce(&mut Json),
    ) -> Result<String> {
        let peers = |peer: &str| -> Result<String> {
            let ids = started.get(peer);
            ids.and_then(|ids| ids.first().cloned())
                .with_context(|| format!("service {peer} is not running"))
        };
        let mut request = self.request(service, name, &peers)?;
        let hash = fingerprint(&request);
        change(&mut request.body);
        let own = [(ONEOFF, "True".to_owned())];
        let mut engine = Engine::new(self.base);
        self.create(&mut engine, service, name, &hash, &own, request)
    }

    fn start(&self, engine: &mut Engine, service: &str, id: &str, name: &str) -> Result<()> {
        engine.call("POST", &format!("/containers/{}/start", encode(id)), None)?;
        say(name, "Started");
        let hooks = self.services[service].definition.get("post_start");
        for hook in hooks.and_then(|v| v.as_sequence()).into_iter().flatten() {
            run_hook(engine, id, hook).with_context(|| format!("{name}: post_start"))?;
        }
        Ok(())
    }
}

/// Run one lifecycle command inside a container and wait for it.
pub(super) fn run_hook(engine: &mut Engine, id: &str, hook: &yaml_serde::Value) -> Result<()> {
    let text = |key: &str| hook.get(key).and_then(yaml_serde::Value::as_str);
    let words = hook.get("command").and_then(yaml_serde::Value::as_sequence);
    let words: Vec<&str> = words
        .into_iter()
        .flatten()
        .filter_map(|w| w.as_str())
        .collect();
    let env = hook
        .get("environment")
        .and_then(yaml_serde::Value::as_mapping);
    let env: Vec<String> = env
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some(format!("{}={}", k.as_str()?, super::schema::scalar(v)?)))
        .collect();
    run_body(
        engine,
        id,
        &json!({
            "AttachStdout": true, "AttachStderr": true, "Cmd": words, "Env": env,
            "User": text("user").unwrap_or_default(),
            "WorkingDir": text("working_dir").unwrap_or_default(),
            "Privileged": hook.get("privileged").and_then(|v| v.as_bool()).unwrap_or(false),
        }),
    )
}

/// Run a program as root and wait for it.
pub(super) fn run_command(engine: &mut Engine, id: &str, words: &[&str]) -> Result<()> {
    let body = json!({"AttachStdout": true, "AttachStderr": true, "Cmd": words, "User": "0:0"});
    run_body(engine, id, &body)
}

fn run_body(engine: &mut Engine, id: &str, body: &Json) -> Result<()> {
    let created = engine.call("POST", &format!("/containers/{id}/exec"), Some(body))?;
    let exec = created["Id"]
        .as_str()
        .context("the engine returned no ID")?;
    let path = format!("/exec/{}", encode(exec));
    let options = json!({"Detach": false, "Tty": false});
    let output = engine.upgrade(&format!("{path}/start"), Some(&options))?;
    let mut last = Vec::new();
    super::output::frames(output, false, |_, data| {
        last.extend_from_slice(data);
        let extra = last.len().saturating_sub(4096);
        last.drain(..extra);
        Ok(())
    })?;
    let code = engine.call("GET", &format!("{path}/json"), None)?["ExitCode"].take();
    ensure!(
        code == 0,
        "the command exited with {code}: {}",
        String::from_utf8_lossy(&last).trim()
    );
    Ok(())
}

/// An archive with the files that a container needs before it starts.
fn pack(uploads: &[Upload]) -> Result<Vec<u8>> {
    let mut archive = tar::Builder::new(Vec::new());
    for file in uploads {
        let mut header = tar::Header::new_gnu();
        header.set_size(file.content.len() as u64);
        header.set_mode(file.mode);
        header.set_uid(file.uid);
        header.set_gid(file.gid);
        let path = file.target.trim_start_matches('/');
        archive.append_data(&mut header, path, file.content.as_bytes())?;
    }
    Ok(archive.into_inner()?)
}

/// Identify the configuration of a container without its own name.
fn fingerprint(request: &Request) -> String {
    let mut hash = Sha256::new();
    hash.update(request.body.to_string());
    hash.update(format!("{:?}{:?}", request.platform, request.uploads));
    format!("{:x}", hash.finalize())
}

/// Hand the anonymous volumes of a replaced container to its successor.
fn keep_volumes(old: &Json, body: &mut Json) {
    let mounts = body["HostConfig"]["Mounts"].as_array().cloned();
    let mut mounts = mounts.unwrap_or_default();
    for mount in old["Mounts"].as_array().into_iter().flatten() {
        let (Some("volume"), Some(name), Some(target)) = (
            mount["Type"].as_str(),
            mount["Name"].as_str(),
            mount["Destination"].as_str(),
        ) else {
            continue;
        };
        match mounts.iter_mut().find(|m| m["Target"] == target) {
            Some(declared) => {
                if declared["Type"] == "volume" && declared.get("Source").is_none() {
                    declared["Source"] = name.into();
                }
            }
            None => mounts.push(json!({"Type": "volume", "Source": name, "Target": target})),
        }
    }
    if !mounts.is_empty() {
        body["HostConfig"]["Mounts"] = mounts.into();
    }
}

fn wait_for(engine: &mut Engine, service: &str, ids: &[String], condition: &str) -> Result<()> {
    for id in ids {
        match condition {
            "service_healthy" => loop {
                let state = state::inspect(engine, id)?["State"].take();
                match state["Health"]["Status"].as_str() {
                    Some("healthy") => break,
                    Some("unhealthy") => bail!("{service} is unhealthy"),
                    None | Some("none") => bail!("{service} has no health check"),
                    _ => ensure!(
                        state["Running"] == true || state["Restarting"] == true,
                        "{service} exited with {} before it was healthy",
                        state["ExitCode"]
                    ),
                }
                thread::sleep(POLL);
            },
            "service_completed_successfully" => {
                let path = format!("/containers/{}/wait", encode(id));
                let code = engine.call("POST", &path, None)?["StatusCode"].take();
                ensure!(code == 0, "{service} exited with {code}");
            }
            _ => (),
        }
    }
    Ok(())
}

/// Wait until every container runs and passes its health check. Containers
/// that others wait for may exit successfully.
pub(super) fn wait_ready(
    engine: &mut Engine,
    started: &BTreeMap<String, Vec<String>>,
    may_exit: &BTreeSet<&str>,
    limit: Option<Duration>,
) -> Result<()> {
    let begin = Instant::now();
    for (service, ids) in started {
        for id in ids {
            loop {
                let state = state::inspect(engine, id)?["State"].take();
                let health = state["Health"]["Status"].as_str().unwrap_or("none");
                let running = state["Running"] == true;
                match health {
                    "unhealthy" => bail!("{service} is unhealthy"),
                    "healthy" | "none" if running => break,
                    _ => (),
                }
                if !running && state["Restarting"] != true && state["Status"] == "exited" {
                    let code = &state["ExitCode"];
                    ensure!(
                        may_exit.contains(&service[..]) && code == 0,
                        "{service} exited with {code}"
                    );
                    break;
                }
                ensure!(
                    limit.is_none_or(|limit| begin.elapsed() < limit),
                    "{service} was not ready in time"
                );
                thread::sleep(POLL);
            }
        }
    }
    Ok(())
}

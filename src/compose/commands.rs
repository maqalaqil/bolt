//! Commands for the containers of a project that already exists. The project
//! name is enough for them, so a Compose file may be missing or changed.
use super::{
    engine::{encode, Engine},
    output::{self, Wanted},
    state::{self, Container},
    times,
};
use crate::cli::{
    args::{Args, Opt},
    format::Format,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Map, Value as Json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::atomic::AtomicBool,
    thread,
};

pub(super) struct Target<'a> {
    pub base: &'a Path,
    pub project: &'a str,
    /// Services of the Compose file, if there is one.
    pub declared: &'a BTreeSet<String>,
    /// The directory that must have started the project. `-p` lifts this.
    pub dir: Option<&'a Path>,
    /// Volumes of an earlier version, which have no labels.
    pub old_volumes: &'a [String],
}

pub(super) fn handles(command: &str) -> bool {
    matches!(
        command,
        "images"
            | "commit"
            | "cp"
            | "export"
            | "kill"
            | "logs"
            | "pause"
            | "port"
            | "ps"
            | "restart"
            | "rm"
            | "start"
            | "stats"
            | "stop"
            | "top"
            | "unpause"
            | "wait"
    )
}

impl Target<'_> {
    pub fn run(&self, command: &str, args: Vec<String>) -> Result<i32> {
        match command {
            "images" => self.images(args),
            "commit" => self.commit(args),
            "cp" => self.copy(args),
            "export" => self.export(args),
            "kill" => self.kill(args),
            "logs" => self.logs(args),
            "pause" | "unpause" => self.pause(command, args),
            "port" => self.port(args),
            "ps" => self.ps(args),
            "restart" | "stop" => self.restart(command, args),
            "rm" => self.rm(args),
            "start" => self.start(args),
            "stats" => self.stats(args),
            "top" => self.top(args),
            "wait" => self.wait(args),
            _ => bail!("unknown command {command}"),
        }
    }

    /// All containers, unless another directory started the project.
    pub fn all(&self, engine: &mut Engine) -> Result<Vec<Container>> {
        let found = state::containers(engine, self.project)?;
        if let Some(dir) = self.dir {
            state::same_directory(&found, self.project, dir)?;
        }
        Ok(found)
    }

    /// Containers of the named services, or of all. Naming a service that
    /// does not exist is an error.
    pub fn containers(&self, engine: &mut Engine, services: &[String]) -> Result<Vec<Container>> {
        let mut found = self.all(engine)?;
        for name in services {
            ensure!(
                self.declared.contains(name) || found.iter().any(|c| c.service() == name),
                "no such service: {name}"
            );
        }
        found.retain(|c| !c.oneoff());
        if !services.is_empty() {
            found.retain(|c| services.iter().any(|name| name == c.service()));
        }
        Ok(found)
    }

    /// One container of a service.
    pub fn replica(
        &self,
        engine: &mut Engine,
        service: &str,
        number: Option<&str>,
    ) -> Result<Container> {
        let number: Option<u32> = number
            .map(|text| text.parse().context("expected a container number"))
            .transpose()?
            .filter(|number| *number > 0);
        let found = self.containers(engine, &[service.to_owned()])?;
        let running = found.iter().position(Container::running);
        let mut found = found;
        let index = match number {
            Some(number) => found.iter().position(|c| c.number() == number),
            None => running,
        };
        let index = index.with_context(|| match number {
            Some(number) => format!("service {service} has no container {number}"),
            None => format!("service {service} is not running"),
        })?;
        Ok(found.swap_remove(index))
    }

    /// Act on containers at the same time, but keep dependency order between
    /// services. `reverse` handles dependents first.
    pub fn ordered(
        &self,
        containers: &[Container],
        reverse: bool,
        act: impl Fn(&mut Engine, &Container) -> Result<()> + Sync,
    ) -> Result<()> {
        let mut levels = levels(containers);
        if reverse {
            levels.reverse();
        }
        for level in levels {
            parallel(self.base, &level, &act)?;
        }
        Ok(())
    }

    fn start(&self, args: Vec<String>) -> Result<i32> {
        let usage = "usage: bolt compose start [SERVICE...]";
        let args = Args::parse(args, usage, &[])?;
        let mut engine = Engine::new(self.base);
        let found = self.containers(&mut engine, args.names(0, usize::MAX)?)?;
        ensure!(
            !found.is_empty(),
            "project {} has no container to start",
            self.project
        );
        self.ordered(&found, false, |engine, container| {
            if !container.running() {
                engine.call("POST", &container.path("start"), None)?;
                say(container, "Started");
            }
            Ok(())
        })?;
        Ok(0)
    }

    fn restart(&self, command: &str, args: Vec<String>) -> Result<i32> {
        let usage = if command == "stop" {
            "usage: bolt compose stop [-t SECONDS] [SERVICE...]"
        } else {
            "usage: bolt compose restart [-t SECONDS] [--no-deps] [SERVICE...]"
        };
        let mut known = vec![Opt::value("--timeout", Some("-t"))];
        if command == "restart" {
            known.push(Opt::flag("--no-deps", None));
        }
        let args = Args::parse(args, usage, &known)?;
        let query = match args.get("--timeout") {
            Some(text) => format!("{command}?t={}", seconds(text)?),
            None => command.to_owned(),
        };
        let mut engine = Engine::new(self.base);
        let names = args.names(0, usize::MAX)?;
        let mut found = self.containers(&mut engine, names)?;
        if command == "restart" && !names.is_empty() && !args.has("--no-deps") {
            // Dependents that asked for it restart too.
            let all = self.containers(&mut engine, &[])?;
            found.extend(all.into_iter().filter(|c| {
                !names.iter().any(|name| name == c.service())
                    && c.running()
                    && c.dependencies()
                        .any(|(peer, _, restart)| restart && names.iter().any(|n| n == peer))
            }));
        }
        let done = if command == "stop" {
            "Stopped"
        } else {
            "Restarted"
        };
        self.ordered(&found, command == "stop", |engine, container| {
            if command == "restart" || container.running() {
                engine.call("POST", &container.path(&query), None)?;
                say(container, done);
            }
            Ok(())
        })?;
        Ok(0)
    }

    fn kill(&self, args: Vec<String>) -> Result<i32> {
        let usage = "usage: bolt compose kill [-s SIGNAL] [--remove-orphans] [SERVICE...]";
        let known = [
            Opt::value("--signal", Some("-s")),
            Opt::flag("--remove-orphans", None),
        ];
        let args = Args::parse(args, usage, &known)?;
        let signal = encode(args.get("--signal").unwrap_or("SIGKILL"));
        let mut engine = Engine::new(self.base);
        let found = self.containers(&mut engine, args.names(0, usize::MAX)?)?;
        self.ordered(&found, true, |engine, container| {
            if container.running() {
                engine.call(
                    "POST",
                    &container.path(&format!("kill?signal={signal}")),
                    None,
                )?;
                say(container, "Killed");
            }
            Ok(())
        })?;
        if args.has("--remove-orphans") {
            self.remove_orphans(&mut engine)?;
        }
        Ok(0)
    }

    pub fn orphans(&self, engine: &mut Engine) -> Result<Vec<Container>> {
        let mut found = self.all(engine)?;
        found.retain(|c| c.oneoff() || !self.declared.contains(c.service()));
        Ok(found)
    }

    pub fn remove_orphans(&self, engine: &mut Engine) -> Result<()> {
        let orphans = self.orphans(engine)?;
        parallel(
            self.base,
            &orphans.iter().collect::<Vec<_>>(),
            &|engine, container| {
                state::stop(engine, &container.id, None)?;
                state::remove(engine, &container.id, true)?;
                say(container, "Removed");
                Ok(())
            },
        )
    }

    fn pause(&self, command: &str, args: Vec<String>) -> Result<i32> {
        let usage = "usage: bolt compose pause|unpause [SERVICE...]";
        let args = Args::parse(args, usage, &[])?;
        let mut engine = Engine::new(self.base);
        let found = self.containers(&mut engine, args.names(0, usize::MAX)?)?;
        let (from, done) = match command {
            "pause" => ("running", "Paused"),
            _ => ("paused", "Unpaused"),
        };
        self.ordered(&found, command == "pause", |engine, container| {
            if container.state == from {
                engine.call("POST", &container.path(command), None)?;
                say(container, done);
            }
            Ok(())
        })?;
        Ok(0)
    }

    fn rm(&self, args: Vec<String>) -> Result<i32> {
        let usage = "usage: bolt compose rm [-f] [-s] [-v] [SERVICE...]";
        let known = [
            Opt::flag("--force", Some("-f")),
            Opt::flag("--stop", Some("-s")),
            Opt::flag("--volumes", Some("-v")),
        ];
        let args = Args::parse(args, usage, &known)?;
        let mut engine = Engine::new(self.base);
        let mut found = self.containers(&mut engine, args.names(0, usize::MAX)?)?;
        if args.has("--stop") {
            self.ordered(&found, true, |engine, container| {
                state::stop(engine, &container.id, None)
            })?;
        } else {
            found.retain(|c| !c.running());
        }
        if found.is_empty() {
            println!("No stopped containers");
            return Ok(0);
        }
        if !args.has("--force") {
            let names: Vec<&str> = found.iter().map(|c| c.name.as_str()).collect();
            eprint!("Going to remove {}\nAre you sure? [yN] ", names.join(", "));
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            if !matches!(answer.trim(), "y" | "Y" | "yes") {
                return Ok(0);
            }
        }
        self.ordered(&found, true, |engine, container| {
            state::remove(engine, &container.id, args.has("--volumes"))?;
            say(container, "Removed");
            Ok(())
        })?;
        Ok(0)
    }

    fn ps(&self, args: Vec<String>) -> Result<i32> {
        let usage = "usage: bolt compose ps [-a] [-q] [--services] [--format table|json|TEMPLATE] [--status STATUS]... [--filter status=STATUS] [--no-trunc] [--orphans[=false]] [SERVICE...]";
        let known = [
            Opt::flag("--all", Some("-a")),
            Opt::flag("--quiet", Some("-q")),
            Opt::flag("--services", None),
            Opt::flag("--no-trunc", None),
            Opt::flag("--orphans", None),
            Opt::value("--format", None),
            Opt::value("--status", None),
            Opt::value("--filter", None),
        ];
        let without = args.iter().any(|arg| arg == "--orphans=false");
        let args = args
            .into_iter()
            .filter(|arg| !arg.starts_with("--orphans="));
        let args = Args::parse(args.collect(), usage, &known)?;
        let mut states: Vec<&str> = args.all("--status").collect();
        for filter in args.all("--filter") {
            let state = filter.strip_prefix("status=");
            states.push(state.context("expected --filter status=STATUS")?);
        }
        let mut engine = Engine::new(self.base);
        let mut found = self.containers(&mut engine, args.names(0, usize::MAX)?)?;
        if !states.is_empty() {
            found.retain(|c| states.contains(&c.state.as_str()));
        } else if !args.has("--all") {
            found.retain(Container::running);
        }
        if without {
            found.retain(|c| self.declared.contains(c.service()));
        }
        if args.has("--services") {
            let names: BTreeSet<&str> = found.iter().map(Container::service).collect();
            names.iter().for_each(|name| println!("{name}"));
            return Ok(0);
        }
        if args.has("--quiet") {
            found.iter().for_each(|c| println!("{}", c.id));
            return Ok(0);
        }
        let whole = args.has("--no-trunc");
        match args.get("--format") {
            None | Some("table") => {
                let rows: Vec<_> = found.iter().map(|c| c.row(whole)).collect();
                let head = [
                    "NAME", "IMAGE", "COMMAND", "SERVICE", "CREATED", "STATUS", "PORTS",
                ];
                output::table(&head, &rows);
            }
            Some(format) => {
                let format = Format::parse(Some(format))?;
                for container in &found {
                    println!(
                        "{}",
                        format.render(&container.details(self.project, whole))?
                    );
                }
            }
        }
        Ok(0)
    }

    fn logs(&self, args: Vec<String>) -> Result<i32> {
        let usage = "usage: bolt compose logs [-f] [-t] [-n|--tail N] [--since TIME] [--until TIME] [--index N] [--no-color] [--no-log-prefix] [SERVICE...]";
        let known = [
            Opt::flag("--follow", Some("-f")),
            Opt::flag("--timestamps", Some("-t")),
            Opt::flag("--no-color", None),
            Opt::flag("--no-log-prefix", None),
            Opt::value("--tail", Some("-n")),
            Opt::value("--since", None),
            Opt::value("--until", None),
            Opt::value("--index", None),
        ];
        let args = Args::parse(args, usage, &known)?;
        let time = |name| args.get(name).map(times::instant).transpose();
        let wanted = Wanted {
            follow: args.has("--follow"),
            timestamps: args.has("--timestamps"),
            tail: args.get("--tail").map(str::to_owned),
            since: time("--since")?,
            until: time("--until")?,
            plain: args.has("--no-color"),
            bare: args.has("--no-log-prefix"),
        };
        let mut engine = Engine::new(self.base);
        let mut found = self.containers(&mut engine, args.names(0, usize::MAX)?)?;
        if let Some(index) = args.get("--index") {
            let index: u32 = index.parse().context("expected a container number")?;
            found.retain(|c| c.number() == index);
        }
        output::show(
            self.base,
            self.project,
            &found,
            &wanted,
            &AtomicBool::new(false),
        )?;
        Ok(0)
    }

    fn port(&self, args: Vec<String>) -> Result<i32> {
        let usage = "usage: bolt compose port [--protocol tcp|udp] [--index N] SERVICE PORT";
        let known = [Opt::value("--protocol", None), Opt::value("--index", None)];
        let args = Args::parse(args, usage, &known)?;
        let [service, port] = args.names(2, 2)? else {
            bail!(usage);
        };
        let (port, inline) = match port.split_once('/') {
            Some((port, protocol)) => (port, Some(protocol)),
            None => (port.as_str(), None),
        };
        let protocol = args.get("--protocol").or(inline).unwrap_or("tcp");
        let private: u16 = port.parse().context("expected a container port")?;
        let mut engine = Engine::new(self.base);
        let container = self.replica(&mut engine, service, args.get("--index"))?;
        let ports = container.raw["Ports"].as_array();
        let published = ports.into_iter().flatten().find(|entry| {
            entry["PrivatePort"] == private
                && entry["Type"] == protocol
                && !entry["PublicPort"].is_null()
        });
        let published = published.with_context(|| {
            format!("service {service} does not publish port {private}/{protocol}")
        })?;
        println!("{}", address(published));
        Ok(0)
    }

    fn top(&self, args: Vec<String>) -> Result<i32> {
        let args = Args::parse(args, "usage: bolt compose top [SERVICE...]", &[])?;
        let mut engine = Engine::new(self.base);
        let mut found = self.containers(&mut engine, args.names(0, usize::MAX)?)?;
        found.retain(Container::running);
        let mut head: Vec<String> = vec!["SERVICE".into(), "#".into()];
        let mut rows = Vec::new();
        for container in found {
            let top = engine.call("GET", &container.path("top"), None)?;
            let titles: Vec<String> = serde_json::from_value(top["Titles"].clone())?;
            let lines: Vec<Vec<String>> = serde_json::from_value(top["Processes"].clone())?;
            if head.len() == 2 {
                head.extend(titles);
            }
            for line in lines {
                let own = [
                    container.service().to_owned(),
                    container.number().to_string(),
                ];
                rows.push(own.into_iter().chain(line).collect());
            }
        }
        if !rows.is_empty() {
            output::table(&head.iter().map(String::as_str).collect::<Vec<_>>(), &rows);
        }
        Ok(0)
    }

    fn images(&self, args: Vec<String>) -> Result<i32> {
        let usage = "usage: bolt compose images [-q] [--format table|json] [SERVICE...]";
        let known = [
            Opt::flag("--quiet", Some("-q")),
            Opt::value("--format", None),
        ];
        let args = Args::parse(args, usage, &known)?;
        let mut engine = Engine::new(self.base);
        let found = self.containers(&mut engine, args.names(0, usize::MAX)?)?;
        let mut rows = Vec::new();
        let mut objects = Vec::new();
        for container in found {
            let id = container.raw["ImageID"].as_str().unwrap_or_default();
            let image = engine.call("GET", &format!("/images/{}/json", encode(id)), None)?;
            let (name, tag) = split_tag(&container.image);
            let hex = id.trim_start_matches("sha256:").to_owned();
            let size = image["Size"].as_u64().unwrap_or(0);
            let platform = [&image["Os"], &image["Architecture"], &image["Variant"]];
            let platform: Vec<&str> = platform.iter().filter_map(|v| v.as_str()).collect();
            let platform = platform.join("/").trim_end_matches('/').to_owned();
            let created = image["Created"].as_str().unwrap_or_default();
            let age = times::parse(created)
                .map(|(at, _)| format!("{} ago", times::age(times::now().as_secs() as i64 - at)));
            rows.push(vec![
                container.name.clone(),
                name.to_owned(),
                tag.to_owned(),
                platform.clone(),
                hex.chars().take(12).collect(),
                super::stats::decimal(size),
                age.unwrap_or_default(),
            ]);
            objects.push(json!({
                "ID": id, "ContainerName": container.name, "Repository": name, "Tag": tag,
                "Platform": platform, "Size": size, "Created": created,
            }));
        }
        if args.has("--quiet") {
            let ids: BTreeSet<&str> = objects.iter().filter_map(|o| o["ID"].as_str()).collect();
            ids.iter()
                .for_each(|id| println!("{}", id.trim_start_matches("sha256:")));
            return Ok(0);
        }
        match args.get("--format") {
            None | Some("table") => {
                let head = [
                    "CONTAINER",
                    "REPOSITORY",
                    "TAG",
                    "PLATFORM",
                    "IMAGE ID",
                    "SIZE",
                    "CREATED",
                ];
                output::table(&head, &rows);
            }
            Some("json") => println!("{}", Json::from(objects)),
            Some(_) => bail!(usage),
        }
        Ok(0)
    }

    fn wait(&self, args: Vec<String>) -> Result<i32> {
        let usage = "usage: bolt compose wait SERVICE [SERVICE...]";
        let args = Args::parse(args, usage, &[])?;
        let mut engine = Engine::new(self.base);
        let found = self.containers(&mut engine, args.names(1, usize::MAX)?)?;
        ensure!(!found.is_empty(), "these services have no containers");
        let mut code = 0;
        for container in found {
            let done = engine.call("POST", &container.path("wait"), None)?;
            let status = done["StatusCode"].as_i64().context("invalid wait reply")?;
            println!("{status}");
            if code == 0 {
                code = i32::try_from(status).unwrap_or(1);
            }
        }
        Ok(code)
    }
}

pub(super) fn say(container: &Container, done: &str) {
    eprintln!(" Container {}  {done}", container.name);
}

pub(super) fn seconds(text: &str) -> Result<u32> {
    text.parse()
        .with_context(|| format!("expected whole seconds, not {text:?}"))
}

/// Run an action for each container on its own thread. All of them finish,
/// then the first error counts.
pub(super) fn parallel(
    base: &Path,
    containers: &[&Container],
    act: &(impl Fn(&mut Engine, &Container) -> Result<()> + Sync),
) -> Result<()> {
    if let [only] = containers {
        return act(&mut Engine::new(base), only).with_context(|| only.name.clone());
    }
    thread::scope(|scope| {
        let threads: Vec<_> = containers
            .iter()
            .map(|container| {
                scope.spawn(move || {
                    act(&mut Engine::new(base), container).with_context(|| container.name.clone())
                })
            })
            .collect();
        let mut result = Ok(());
        for thread in threads {
            let done = thread
                .join()
                .unwrap_or_else(|_| Err(anyhow!("a worker thread failed")));
            result = result.and(done);
        }
        result
    })
}

/// Containers by dependency depth. The labels know the dependencies, so this
/// works without the Compose file.
fn levels(containers: &[Container]) -> Vec<Vec<&Container>> {
    let names: BTreeSet<&str> = containers.iter().map(Container::service).collect();
    let mut waits: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for container in containers {
        let peers = container.dependencies().map(|(peer, _, _)| peer);
        let own = waits.entry(container.service()).or_default();
        own.extend(peers.filter(|peer| names.contains(peer)));
    }
    let mut out = Vec::new();
    while !waits.is_empty() {
        let free: BTreeSet<&str> = waits
            .iter()
            .filter(|(_, peers)| !peers.iter().any(|peer| waits.contains_key(peer)))
            .map(|(name, _)| *name)
            .collect();
        // Old containers of a changed project can contradict each other.
        let free = if free.is_empty() {
            waits.keys().copied().collect()
        } else {
            free
        };
        let level = containers.iter().filter(|c| free.contains(c.service()));
        out.push(level.collect());
        waits.retain(|name, _| !free.contains(name));
    }
    out
}

fn address(port: &Json) -> String {
    let ip = port["IP"].as_str().filter(|ip| !ip.is_empty());
    let ip = ip.unwrap_or("0.0.0.0");
    if ip.contains(':') {
        format!("[{ip}]:{}", port["PublicPort"])
    } else {
        format!("{ip}:{}", port["PublicPort"])
    }
}

fn split_tag(image: &str) -> (&str, &str) {
    let name = image.split('@').next().unwrap_or(image);
    match name.rsplit_once(':') {
        Some((name, tag)) if !tag.contains('/') => (name, tag),
        _ => (name, "latest"),
    }
}

impl Container {
    pub fn path(&self, action: &str) -> String {
        format!("/containers/{}/{action}", encode(&self.id))
    }

    /// Service, condition and whether a restart carries over.
    pub fn dependencies(&self) -> impl Iterator<Item = (&str, &str, bool)> {
        let label = self.label("com.docker.compose.depends_on");
        label.split(',').filter_map(|entry| {
            let mut parts = entry.split(':');
            let name = parts.next().filter(|name| !name.is_empty())?;
            let condition = parts.next().unwrap_or("service_started");
            Some((name, condition, parts.next() == Some("true")))
        })
    }

    fn command(&self, whole: bool) -> String {
        let text = self.raw["Command"].as_str().unwrap_or_default();
        if whole || text.chars().count() <= 20 {
            return format!("\"{text}\"");
        }
        let short: String = text.chars().take(19).collect();
        format!("\"{short}…\"")
    }

    fn created(&self) -> String {
        let at = self.raw["Created"].as_i64().unwrap_or(0);
        format!("{} ago", times::age(times::now().as_secs() as i64 - at))
    }

    fn ports(&self) -> String {
        let entries = self.raw["Ports"].as_array();
        let ports: BTreeSet<(u64, String)> = entries
            .into_iter()
            .flatten()
            .map(|port| {
                let inner = format!(
                    "{}/{}",
                    port["PrivatePort"],
                    port["Type"].as_str().unwrap_or("tcp")
                );
                let text = if port["PublicPort"].is_null() {
                    inner
                } else {
                    format!("{}->{inner}", address(port))
                };
                (port["PrivatePort"].as_u64().unwrap_or(0), text)
            })
            .collect();
        let ports: Vec<String> = ports.into_iter().map(|(_, text)| text).collect();
        ports.join(", ")
    }

    fn row(&self, whole: bool) -> Vec<String> {
        vec![
            self.name.clone(),
            self.image.clone(),
            self.command(whole),
            self.service().to_owned(),
            self.created(),
            self.status.clone(),
            self.ports(),
        ]
    }

    /// The fields of `docker compose ps --format json`.
    fn details(&self, project: &str, whole: bool) -> Json {
        let inner = self.status.rsplit_once('(').map(|(_, text)| text);
        let health = match inner.map(|text| text.trim_end_matches(')')) {
            Some(text @ ("healthy" | "unhealthy")) => text,
            Some("health: starting") => "starting",
            _ => "",
        };
        let code = self
            .status
            .strip_prefix("Exited (")
            .and_then(|text| text.split_once(')')?.0.parse::<i64>().ok());
        let publishers: Vec<Json> = self.raw["Ports"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|port| {
                json!({
                    "URL": port["IP"].as_str().unwrap_or_default(),
                    "TargetPort": port["PrivatePort"],
                    "PublishedPort": port["PublicPort"].as_u64().unwrap_or(0),
                    "Protocol": port["Type"],
                })
            })
            .collect();
        let labels: Vec<String> = self
            .labels
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        let networks = self.raw["NetworkSettings"]["Networks"].as_object();
        let networks: Vec<&str> = networks
            .into_iter()
            .flat_map(Map::keys)
            .map(String::as_str)
            .collect();
        let mounts = self.raw["Mounts"].as_array();
        let mounts: Vec<&str> = mounts
            .into_iter()
            .flatten()
            .filter_map(|m| m["Name"].as_str().or(m["Source"].as_str()))
            .collect();
        let id = if whole {
            &self.id[..]
        } else {
            self.id.get(..12).unwrap_or(&self.id)
        };
        json!({
            "Command": self.command(whole),
            "CreatedAt": self.raw["Created"],
            "ExitCode": code.unwrap_or(0),
            "Health": health,
            "ID": id,
            "Image": self.image,
            "Labels": labels.join(","),
            "Mounts": mounts.join(","),
            "Name": self.name,
            "Names": self.name,
            "Networks": networks.join(","),
            "Ports": self.ports(),
            "Project": project,
            "Publishers": publishers,
            "RunningFor": self.created(),
            "Service": self.service(),
            "State": self.state,
            "Status": self.status,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_names_split_like_docker() {
        assert_eq!(split_tag("host:5000/a/b"), ("host:5000/a/b", "latest"));
        assert_eq!(split_tag("a:1@sha256:00"), ("a", "1"));
    }
}

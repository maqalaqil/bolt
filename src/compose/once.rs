//! `run`: one container of a service for a single command.
use super::{
    engine::{encode, Engine},
    launch::Launch,
    session, state, units, up,
};
use crate::cli::args::{Args, Opt};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value as Json};
use std::{collections::BTreeMap, path::Path};

const RUN: &str = "usage: bolt compose run [--rm] [-d] [-T] [-e NAME=VALUE]... [-u USER] [-w DIR] [-v VOLUME]... [-p PORT]... [-l LABEL=VALUE]... [--name NAME] [--entrypoint COMMAND] [--service-ports] [--use-aliases] [--no-deps] [--build] [--remove-orphans] SERVICE [COMMAND] [ARGS...]";

pub(super) fn run_options(args: Vec<String>) -> Result<Args> {
    let known = [
        Opt::flag("--rm", None),
        Opt::flag("--detach", Some("-d")),
        Opt::flag("--no-tty", Some("-T")),
        Opt::flag("--no-TTY", None),
        Opt::flag("--interactive", Some("-i")),
        Opt::flag("--tty", Some("-t")),
        Opt::flag("--service-ports", Some("-P")),
        Opt::flag("--use-aliases", None),
        Opt::flag("--no-deps", None),
        Opt::flag("--build", None),
        Opt::flag("--remove-orphans", None),
        Opt::value("--env", Some("-e")),
        Opt::value("--user", Some("-u")),
        Opt::value("--workdir", Some("-w")),
        Opt::value("--volume", Some("-v")),
        Opt::value("--publish", Some("-p")),
        Opt::value("--label", Some("-l")),
        Opt::value("--name", None),
        Opt::value("--entrypoint", None),
        Opt::value("--pull", None),
    ];
    Args::leading(args, RUN, &known)
}

impl Launch<'_> {
    pub fn run(&self, args: Vec<String>) -> Result<i32> {
        let args = run_options(args)?;
        let [service, command @ ..] = args.names(1, usize::MAX)? else {
            bail!(RUN);
        };
        let mut services = self.selection(std::slice::from_ref(service), args.has("--no-deps"))?;
        let mut engine = Engine::new(self.base);
        let mut existing = self.target.all(&mut engine)?;
        let rebuild = args.has("--build").then_some(true);
        let images = self.images(&mut engine, &services, rebuild, args.get("--pull"))?;
        if args.has("--remove-orphans") {
            self.handle_orphans(&mut engine, &mut existing, true)?;
        }
        // The service itself gets a container of its own, not its replicas.
        let (own, _) = self.project.services.get_key_value(service).context(RUN)?;
        services.insert(own);
        let scales = BTreeMap::from([(own.as_str(), 0)]);
        existing.retain(|c| c.service() != own);
        let choices = up::Choices {
            start: true,
            keep: true,
            ..Default::default()
        };
        let detached = args.has("--detach");
        let without = args.has("--no-tty") || args.has("--no-TTY");
        let terminal = unsafe { libc::isatty(0) == 1 && libc::isatty(1) == 1 };
        let tty = !without && !detached && terminal;
        self.converge(
            &mut engine,
            &services,
            &images,
            &scales,
            choices,
            &mut existing,
            |stack, started| {
                let unique = format!("{:x}", super::times::now().as_nanos() as u64);
                let name = match args.get("--name") {
                    Some(name) => name.to_owned(),
                    None => format!("{}-{own}-run-{unique}", self.loaded.name),
                };
                let mut failed = Ok(());
                let id = stack.one_off(own, &name, &started, |body| {
                    failed = self.adjust(body, &args, command, tty, &name);
                })?;
                failed?;
                if detached {
                    let path = format!("/containers/{}/start", encode(&id));
                    Engine::new(self.base).call("POST", &path, None)?;
                    println!("{id}");
                    return Ok(0);
                }
                let mut engine = Engine::new(self.base);
                let mut found = state::containers(&mut engine, &self.loaded.name)?;
                found.retain(|c| c.id == id);
                let container = found.first().context("the new container is gone")?;
                let result = session::attach(self.base, &mut engine, container, true, true);
                if args.has("--rm") {
                    state::remove(&mut engine, &id, true)?;
                }
                result
            },
        )
    }

    /// Apply the options of `run` to a service's container.
    fn adjust(
        &self,
        body: &mut Json,
        args: &Args,
        command: &[String],
        tty: bool,
        name: &str,
    ) -> Result<()> {
        body["Tty"] = tty.into();
        body["OpenStdin"] = (!args.has("--detach")).into();
        body["StdinOnce"] = (!args.has("--detach")).into();
        if !command.is_empty() {
            body["Cmd"] = json!(command);
        }
        if let Some(entrypoint) = args.get("--entrypoint") {
            body["Entrypoint"] = json!(units::words(entrypoint)?.0);
            if command.is_empty() {
                body["Cmd"] = Json::Null;
            }
        }
        for (option, field) in [("--user", "User"), ("--workdir", "WorkingDir")] {
            if let Some(value) = args.get(option) {
                body[field] = value.into();
            }
        }
        let mut env = body["Env"].as_array().cloned().unwrap_or_default();
        for entry in args.all("--env") {
            let entry = match entry.split_once('=') {
                Some(_) => entry.to_owned(),
                None => match self.source.lookup(entry) {
                    Some(value) => format!("{entry}={value}"),
                    None => continue,
                },
            };
            let key = entry.split('=').next().unwrap_or_default().to_owned();
            env.retain(|old| {
                old.as_str()
                    .is_none_or(|old| old.split('=').next() != Some(&key))
            });
            env.push(entry.into());
        }
        body["Env"] = env.into();
        for label in args.all("--label") {
            let (key, value) = label.split_once('=').unwrap_or((label, ""));
            body["Labels"][key] = value.into();
        }
        let host = &mut body["HostConfig"];
        host["RestartPolicy"] = Json::Null;
        if !args.has("--service-ports") {
            host["PortBindings"] = json!({});
        }
        let mut binds = host["Binds"].as_array().cloned().unwrap_or_default();
        for volume in args.all("--volume") {
            let (source, rest) = volume
                .split_once(':')
                .context("expected -v SOURCE:TARGET")?;
            let path = Path::new(source);
            let source = if source.starts_with(['.', '/', '~']) {
                std::path::absolute(path)?.display().to_string()
            } else {
                source.to_owned()
            };
            binds.push(format!("{source}:{rest}").into());
        }
        host["Binds"] = binds.into();
        let mut bindings = Vec::new();
        for port in args.all("--publish") {
            let (front, protocol) = port.rsplit_once('/').unwrap_or((port, "tcp"));
            let (rest, inner) = front.rsplit_once(':').unwrap_or(("", front));
            let (ip, outer) = rest.rsplit_once(':').unwrap_or(("", rest));
            inner
                .parse::<u16>()
                .with_context(|| format!("invalid port {port:?}"))?;
            let binding = json!([{"HostIp": ip, "HostPort": outer}]);
            bindings.push((format!("{inner}/{protocol}"), binding));
        }
        for (key, binding) in bindings {
            body["HostConfig"]["PortBindings"][&key] = binding;
            body["ExposedPorts"][&key] = json!({});
        }
        if !args.has("--use-aliases") {
            let endpoints = body["NetworkingConfig"]["EndpointsConfig"].as_object_mut();
            for endpoint in endpoints.into_iter().flat_map(|e| e.values_mut()) {
                endpoint["Aliases"] = json!([name]);
            }
        }
        Ok(())
    }
}

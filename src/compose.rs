//! Compose projects. `load` reads a file exactly like Docker Compose, `plan`
//! maps it to the runtime, and this module runs the commands. Batch jobs keep
//! their sequential behavior. Service stacks use the supervisor.
mod commands;
mod container;
mod document;
mod dotenv;
mod down;
mod engine;
mod files;
mod forms;
mod images;
mod launch;
mod listing;
mod load;
mod merge;
mod once;
mod output;
mod patterns;
mod plan;
mod publish;
mod schema;
mod session;
mod state;
mod stats;
mod template;
mod times;
mod transfer;
mod units;
mod up;
mod variables;
mod watch;

use crate::{build, mounts, registry, runtime, supervisor};
use anyhow::{bail, ensure, Context, Result};
use load::{Loaded, Options, Source};
use plan::{Legacy, Notes, Project};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const USAGE: &str = "bolt compose [-f FILE]... [-p NAME] [--env-file FILE]... [--profile NAME]... [--project-directory DIR] config [--services | --images | --volumes | --networks | --profiles | --quiet | -q] [--format yaml|json] [--no-interpolate] | build [SERVICE...] | pull [SERVICE...] | up [-d] [--build] [--no-deps] [--wait] [--wait-timeout SECONDS] [--exit-code-from SERVICE] [SERVICE...] | env [ls [--json] | set NAME[=VALUE]... | rm NAME... | rm --all] | ps | logs [--tail N] [SERVICE] | port SERVICE CONTAINER_PORT[/tcp] | exec [-T | -t] [-i] [-e NAME=VALUE] [-w PATH] SERVICE PROGRAM [args...] | down [-t|--timeout SECONDS]";

fn wait_timeout(seconds: &str) -> Result<Duration> {
    let valid = "expected --wait-timeout in whole seconds from 1 to 3600";
    ensure!(seconds.bytes().all(|b| b.is_ascii_digit()), valid);
    let seconds: u64 = seconds.parse().context(valid)?;
    ensure!((1..=3600).contains(&seconds), valid);
    Ok(Duration::from_secs(seconds))
}

#[derive(Default)]
struct Up {
    detached: bool,
    rebuild: bool,
    wait: Option<Duration>,
    exit_from: Option<String>,
    alone: bool,
}

impl Up {
    /// Return the options and the services to start.
    fn parse(mut args: impl Iterator<Item = OsString>) -> Result<(Self, Vec<String>)> {
        let mut up = Self::default();
        let mut names = Vec::new();
        let mut wait = false;
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next()
                    .and_then(|s| s.into_string().ok())
                    .context(USAGE)
            };
            match arg.to_str().context(USAGE)? {
                "-d" | "--detach" if !up.detached => up.detached = true,
                "--build" if !up.rebuild => up.rebuild = true,
                "--no-deps" => up.alone = true,
                "--wait" if !wait => wait = true,
                "--wait-timeout" if up.wait.is_none() => up.wait = Some(wait_timeout(&value()?)?),
                "--exit-code-from" if up.exit_from.is_none() => up.exit_from = Some(value()?),
                name if !name.starts_with('-') => names.push(name.to_owned()),
                key => match key.strip_prefix("--wait-timeout=") {
                    Some(seconds) if up.wait.is_none() => up.wait = Some(wait_timeout(seconds)?),
                    _ => bail!(USAGE),
                },
            }
        }
        up.wait = up.wait.or_else(|| wait.then(|| Duration::from_secs(120)));
        up.detached |= up.wait.is_some();
        ensure!(
            !up.detached || up.exit_from.is_none(),
            "--exit-code-from requires foreground mode"
        );
        Ok((up, names))
    }
}

fn text_args(args: impl Iterator<Item = OsString>) -> Result<Vec<String>> {
    args.map(|arg| arg.into_string().ok())
        .collect::<Option<_>>()
        .context("arguments must be UTF-8")
}

fn service_names(args: impl Iterator<Item = OsString>) -> Result<Vec<String>> {
    args.map(|arg| arg.into_string().ok().filter(|name| !name.starts_with('-')))
        .collect::<Option<_>>()
        .context(USAGE)
}

/// Options before the command select the project.
fn project_options(
    args: &mut std::iter::Peekable<std::vec::IntoIter<OsString>>,
) -> Result<Options> {
    let mut options = Options::default();
    while let Some(arg) = args.next_if(|arg| arg.to_str().is_some_and(|s| s.starts_with('-'))) {
        let arg = arg.into_string().ok().context(USAGE)?;
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.into())),
            _ => (arg.as_str(), None),
        };
        let value = inline.or_else(|| args.next()).context(USAGE)?;
        let text = || value.to_str().map(str::to_owned).context(USAGE);
        let unique = match flag {
            "-f" | "--file" => {
                options.files.push(PathBuf::from(&value));
                true
            }
            "-p" | "--project-name" => options.name.replace(text()?).is_none(),
            "--project-directory" => options.directory.replace(PathBuf::from(&value)).is_none(),
            "--env-file" => {
                options.env_files.push(PathBuf::from(&value));
                true
            }
            "--profile" => {
                options.profiles.push(text()?);
                true
            }
            _ => bail!(USAGE),
        };
        ensure!(unique, "duplicate {flag}");
    }
    Ok(options)
}

pub fn execute(base: &Path, args: Vec<OsString>) -> Result<i32> {
    if matches!(args.as_slice(), [flag] if flag == "--help" || flag == "-h") {
        println!("{USAGE}\nRun finite jobs or supervise a private service stack.");
        println!("Use up --wait to detach once services are ready. --wait-timeout sets the limit in seconds (default 120, maximum 3600) and implies --wait.");
        return Ok(0);
    }
    let mut args = args.into_iter().peekable();
    let mut options = project_options(&mut args)?;
    let action = args
        .next()
        .and_then(|a| a.into_string().ok())
        .context(USAGE)?;
    if action == "env" {
        let args = text_args(args)?;
        return variables::execute(base, &options, &args);
    }
    if std::env::var_os("BOLT_COMPOSE_ENGINE").is_some() && action != "config" {
        let help = args.peek().is_some_and(|arg| arg == "--help");
        if help {
            // Help needs no Compose file.
            options.name.get_or_insert_with(|| "help".into());
        }
        return match on_engine(base, &action, args, &mut options) {
            // Each command reports its usage as the error of a wrong call.
            Err(usage) if help && usage.to_string().starts_with("usage:") => {
                println!("{usage}");
                Ok(0)
            }
            result => result,
        };
    }
    let mut source = Source::locate(base, &options)?;
    if matches!(action.as_str(), "exec" | "port" | "logs" | "down" | "ps") {
        // Only the project name identifies the target. The file may have
        // changed since startup, so never plan or rebuild it here.
        let name = source.name(&options)?;
        let key = supervisor::select(base, &name, &source.origin(), options.name.is_some())?
            .unwrap_or_else(|| supervisor::project_key(&name));
        return supervised(base, &key, &action, args);
    }
    if action == "config" {
        return config(base, &mut source, &mut options, args);
    }
    let up = match action.as_str() {
        "up" => {
            let (up, names) = Up::parse(args)?;
            options.named = names;
            Some(up)
        }
        "pull" | "build" => {
            options.named = service_names(args)?;
            None
        }
        _ => bail!(USAGE),
    };
    let legacy = legacy(base, &source, &options)?;
    let loaded = source.load(&options)?;
    let mut project = Project::new(&loaded.root)?;
    // Only `up` starts dependencies, so only `up` needs their images.
    let alone = up.as_ref().is_none_or(|up| up.alone);
    project.select(&options.named, alone);
    let environments = project.environments(&source)?;
    let notes = Notes::default();
    let mut steps = project.plan(&loaded, &environments, &legacy, &notes)?;
    notes.print();
    if let Some(name) = up.as_ref().and_then(|up| up.exit_from.as_ref()) {
        ensure!(
            project.services.contains_key(name),
            "unknown exit service {name}"
        );
    }

    let old_volumes = legacy.used.get();
    let mut lease = match up {
        Some(_) => supervisor::vacant(base, &loaded.name, &source.origin(), old_volumes)?,
        None => None,
    };

    if up.is_some() {
        let mounts = steps.iter().flat_map(|step| &step.job.mounts);
        supervisor::check_earlier(base, &mounts.map(|mount| mount.host_path(base)).collect())?;
    }

    // Fail before any build or launch, even if only the final service
    // references a missing external volume. The foreground process keeps
    // these leases through batch completion or detached startup.
    let external_leases = if up.is_some() {
        mounts::hold_external(base, steps.iter().flat_map(|s| &s.job.mounts))?
    } else {
        Vec::new()
    };

    if action != "pull" {
        let rebuild = up.as_ref().is_none_or(|up| up.rebuild);
        let mut built = BTreeSet::new();
        for step in &steps {
            let Some(build) = &project.services[&step.name].build else {
                continue;
            };
            // Services may share one build under one image name.
            if built.insert(&step.image)
                && (rebuild
                    || !crate::image::present(
                        base,
                        "tags",
                        &crate::image::stored_name(base, &step.image)?,
                    )?)
            {
                build::execute(base, build.arguments(&step.image)?)?;
            }
        }
        if action == "build" {
            return Ok(0);
        }
    }
    let mut images = BTreeMap::new();
    for step in &steps {
        if let std::collections::btree_map::Entry::Vacant(entry) = images.entry(step.image.clone())
        {
            entry.insert(
                registry::resolve(base, &step.image).with_context(|| {
                    format!("resolving {} for service {}", step.image, step.name)
                })?,
            );
            if action == "pull" {
                println!("{} ready", step.image);
            }
        }
    }
    let Some(up) = up else { return Ok(0) };
    // A missing executable in a later service must fail before the first
    // job can run, even in a sequential batch.
    for step in &mut steps {
        images[&step.image]
            .apply(&mut step.job, false)
            .with_context(|| format!("service {}", step.name))?;
    }
    for path in steps.iter().flat_map(|step| &step.create) {
        if !path.try_exists()? {
            fs::create_dir_all(path)
                .with_context(|| format!("creating bind source {}", path.display()))?;
        }
    }
    let services = up.detached
        || up.exit_from.is_some()
        || loaded.explicit_start
        || steps.iter().any(|s| {
            s.job.network.enabled() || s.health.is_some() || s.restart != supervisor::Restart::Never
        });
    if services {
        let (labels, jobs): (Vec<_>, Vec<_>) = steps
            .into_iter()
            .map(|s| {
                let label = (s.name, s.image, s.completed, s.healthy);
                (label, (s.job, s.health, s.restart))
            })
            .unzip();
        fn names(list: &[String]) -> Vec<&str> {
            list.iter().map(String::as_str).collect()
        }
        let tasks = labels
            .iter()
            .zip(jobs)
            .map(
                |((name, image, completed, healthy), (job, health, restart))| supervisor::Task {
                    name,
                    identity: None,
                    image: images[image].root.clone(),
                    job,
                    completed: names(completed),
                    started: project.services[name]
                        .depends_on
                        .keys()
                        .map(String::as_str)
                        .collect(),
                    healthy: names(healthy),
                    health,
                    restart,
                },
            )
            .collect();
        let origin = source.origin();
        // The supervisor takes this lock for as long as it runs.
        drop(lease.take());
        return supervisor::start(
            base,
            supervisor::Key {
                name: &supervisor::project_key(&loaded.name),
                file: Some(&origin),
                old_volumes,
            },
            tasks,
            up.detached,
            up.exit_from.as_deref(),
            up.wait,
            external_leases,
        );
    }
    for step in steps {
        eprintln!("bolt: starting {}", step.name);
        let code = runtime::run(&images[&step.image], step.job)
            .with_context(|| format!("running {}", step.name))?;
        if code != 0 {
            eprintln!("bolt: {} exited with {code}", step.name);
            return Ok(code);
        }
    }
    Ok(0)
}

/// Control a project that has its own supervisor instead of the engine.
fn supervised(
    base: &Path,
    key: &str,
    action: &str,
    mut args: std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<i32> {
    match action {
        "exec" => crate::exec::execute(base, Some(key), args.collect()),
        "port" => supervisor::port(base, Some(key), args),
        "logs" => supervisor::compose_logs(base, key, args),
        "down" => {
            let grace = supervisor::stop_timeout(&mut args)?;
            ensure!(args.next().is_none(), USAGE);
            supervisor::stop(base, key, grace)
        }
        "ps" => {
            ensure!(args.next().is_none(), USAGE);
            supervisor::request(base, key, action, None)
        }
        _ => bail!(
            "an earlier version of Bolt still runs this project. Only ps, logs, port, exec and down work until you stop it with bolt compose down"
        ),
    }
}

/// Run a command through the engine, which owns the containers.
fn on_engine(
    base: &Path,
    action: &str,
    args: impl Iterator<Item = OsString>,
    options: &mut Options,
) -> Result<i32> {
    let args = args
        .map(OsString::into_string)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| anyhow::anyhow!("arguments must be UTF-8"))?;
    match action {
        "ls" => return listing::projects(base, args),
        "version" => return listing::version(args),
        _ => (),
    }
    if commands::handles(action)
        || matches!(action, "attach" | "down" | "events" | "exec" | "volumes")
    {
        // The project name identifies the containers. A broken or missing
        // file must not keep anyone from stopping them.
        let mut dir = None;
        let mut old_volumes = Vec::new();
        let (project, declared) = match Source::locate(base, options) {
            Ok(mut source) => {
                let name = source.name(options)?;
                let file = &source.origin();
                if let Some(key) = supervisor::select(base, &name, file, options.name.is_some())? {
                    let args = args.into_iter().map(OsString::from).peekable();
                    return supervised(base, &key, action, args);
                }
                old_volumes = legacy(base, &source, options)?.all()?;
                let declared = declared(&mut source, options).unwrap_or_default();
                dir = options.name.is_none().then_some(source.dir);
                (name, declared)
            }
            Err(e) => match options.name.clone().filter(|_| options.files.is_empty()) {
                Some(name) => (name, BTreeSet::new()),
                None => return Err(e),
            },
        };
        let target = commands::Target {
            base,
            project: &project,
            declared: &declared,
            dir: dir.as_deref(),
            old_volumes: &old_volumes,
        };
        return match action {
            "down" => target.down(args),
            "events" => target.events(args),
            "exec" => target.exec(args),
            "volumes" => target.volumes(args),
            "attach" => target.attach(args),
            _ => target.run(action, args),
        };
    }
    ensure!(
        matches!(
            action,
            "up" | "create" | "run" | "build" | "pull" | "push" | "scale" | "watch"
        ),
        USAGE
    );
    options.named = launch::named(action, &args)?;
    let mut source = Source::locate(base, options)?;
    let legacy = legacy(base, &source, options)?;
    let loaded = source.load(options)?;
    let project = Project::new(&loaded.root)?;
    let environments = project.environments(&source)?;
    let declared = declared(&mut source, options)?;
    if !matches!(action, "build" | "pull" | "push") {
        let found =
            supervisor::select(base, &loaded.name, &source.origin(), options.name.is_some())?;
        ensure!(
            found.is_none(),
            "an earlier version of Bolt still runs this project. Stop it with bolt compose down, then try again"
        );
    }
    let target = commands::Target {
        base,
        project: &loaded.name,
        declared: &declared,
        dir: options.name.is_none().then_some(&*source.dir),
        old_volumes: &[],
    };
    let launch = launch::Launch {
        base,
        source: &source,
        loaded: &loaded,
        project: &project,
        environments: &environments,
        target: &target,
        legacy: &legacy,
    };
    match action {
        "run" => launch.run(args),
        "build" => launch.build(args),
        "pull" => launch.pull(args),
        "push" => launch.push(args),
        "scale" => launch.scale(args),
        "watch" => launch.watch(args),
        _ => launch.up(args, action == "create"),
    }
}

/// Every service of the file, also those without an active profile.
fn declared(source: &mut Source, options: &Options) -> Result<BTreeSet<String>> {
    let every = Options {
        files: options.files.clone(),
        directory: options.directory.clone(),
        name: options.name.clone(),
        env_files: options.env_files.clone(),
        profiles: vec!["*".into()],
        named: Vec::new(),
        literal: options.literal,
    };
    Ok(source.load(&every)?.keys("services"))
}

/// A project under another name with `-p` starts with its own volumes. Call
/// this before `load`, which makes the chosen name the usual one.
fn legacy(base: &Path, source: &Source, options: &Options) -> Result<Legacy> {
    let usual = match &options.name {
        // Earlier versions did not read standard input.
        _ if source.files[0] == Path::new("-") => false,
        Some(name) => source.usual_name().is_ok_and(|usual| *name == usual),
        None => true,
    };
    Ok(Legacy {
        volumes: base.join("volumes"),
        prefix: usual.then(|| supervisor::path_key(&source.origin())),
        used: Cell::new(false),
    })
}

fn config(
    base: &Path,
    source: &mut Source,
    options: &mut Options,
    mut args: impl Iterator<Item = OsString>,
) -> Result<i32> {
    let mut selector = None;
    let mut json = None;
    while let Some(arg) = args.next() {
        let arg = arg.into_string().ok().context(USAGE)?;
        match arg.split_once('=').unwrap_or((&arg, "")) {
            ("--no-interpolate", "") => options.literal = true,
            ("--format", inline) if json.is_none() => {
                let format = match inline {
                    "" => args.next().and_then(|s| s.into_string().ok()),
                    value => Some(value.to_owned()),
                };
                json = Some(match format.as_deref() {
                    Some("json") => true,
                    Some("yaml") => false,
                    _ => bail!("expected --format yaml or json"),
                });
            }
            (
                flag @ ("--services" | "--images" | "--volumes" | "--networks" | "--profiles"
                | "--quiet" | "-q"),
                "",
            ) if selector.is_none() => selector = Some(flag.to_owned()),
            _ => bail!(USAGE),
        }
    }
    let legacy = legacy(base, source, options)?;
    let loaded = source.load(options)?;
    let project = Project::new(&loaded.root)?;
    let environments = project.environments(source)?;
    // Docker would accept this file. Say what `up` cannot run, since this
    // command is the way to check a project before moving it.
    let notes = Notes::default();
    let plan = project.plan(&loaded, &environments, &legacy, &notes);
    notes.print();
    if let Err(e) = plan {
        eprintln!("bolt: warning: bolt compose up cannot run this project: {e:#}");
    }
    match selector.as_deref() {
        None => print_project(&loaded, options.literal, json == Some(true))?,
        Some("--services") => {
            for name in plan::order(&project.services)? {
                println!("{name}");
            }
        }
        Some("--images") => {
            for name in plan::order(&project.services)? {
                println!("{}", project.services[name].image(&loaded.name, name));
            }
        }
        Some("--profiles") => {
            for name in &loaded.profiles {
                println!("{name}");
            }
        }
        Some(section @ ("--volumes" | "--networks")) => {
            for name in loaded.keys(&section[2..]) {
                println!("{name}");
            }
        }
        Some(_) => (),
    }
    Ok(0)
}

fn print_project(loaded: &Loaded, literal: bool, json: bool) -> Result<()> {
    let project = yaml_serde::Value::Mapping(load::used(&loaded.root));
    let project = if literal {
        project
    } else {
        load::escape(&project)
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&project)?);
    } else {
        print!("{}", yaml_serde::to_string(&project)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_deadlines_use_bounded_whole_seconds() {
        for (arg, seconds) in [("1", 1), ("120", 120), ("3600", 3600)] {
            assert_eq!(wait_timeout(arg).unwrap(), Duration::from_secs(seconds));
        }
        for arg in [
            "",
            "0",
            "-1",
            "+4",
            "1.5",
            "50ms",
            "3601",
            "18446744073709551616",
        ] {
            assert!(wait_timeout(arg).is_err(), "{arg}");
        }
    }
}

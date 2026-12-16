//! Commands that only read: projects, events, volumes and the version.
use super::{
    commands::Target,
    engine::{encode, label_filter, Engine},
    output,
    state::{self, PROJECT, SERVICE},
    times,
};
use crate::cli::{
    args::{Args, Opt},
    format::Format,
};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value as Json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader, Write},
    path::Path,
};

/// Every project with containers, not only the current one.
pub(super) fn projects(base: &Path, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt compose ls [-a] [-q] [--format table|json] [--filter name=TEXT]...";
    let known = [
        Opt::flag("--all", Some("-a")),
        Opt::flag("--quiet", Some("-q")),
        Opt::value("--format", None),
        Opt::value("--filter", None),
    ];
    let args = Args::parse(args, usage, &known)?;
    args.names(0, 0)?;
    let mut wanted = Vec::new();
    for filter in args.all("--filter") {
        wanted.push(filter.strip_prefix("name=").context(usage)?);
    }
    let path = format!(
        "/containers/json?all=1&filters={}",
        label_filter(&[PROJECT.into()])
    );
    let found = Engine::new(base).call("GET", &path, None)?;
    let mut projects: BTreeMap<String, (BTreeMap<String, u32>, BTreeSet<String>)> = BTreeMap::new();
    for container in found.as_array().context("invalid container list")? {
        let label = |name: &str| container["Labels"][name].as_str().unwrap_or_default();
        let state = container["State"].as_str().unwrap_or_default();
        if !args.has("--all") && !matches!(state, "running" | "paused" | "restarting") {
            continue;
        }
        let (states, files) = projects.entry(label(PROJECT).to_owned()).or_default();
        *states.entry(state.to_owned()).or_default() += 1;
        let config = label("com.docker.compose.project.config_files").split(',');
        files.extend(config.filter(|f| !f.is_empty()).map(str::to_owned));
    }
    projects.retain(|name, _| wanted.is_empty() || wanted.iter().any(|text| name.contains(text)));
    if args.has("--quiet") {
        projects.keys().for_each(|name| println!("{name}"));
        return Ok(0);
    }
    let rows: Vec<Vec<String>> = projects
        .into_iter()
        .map(|(name, (states, files))| {
            let states = states
                .iter()
                .map(|(state, count)| format!("{state}({count})"));
            let files: Vec<String> = files.into_iter().collect();
            vec![name, states.collect::<Vec<_>>().join(", "), files.join(",")]
        })
        .collect();
    match args.get("--format") {
        None | Some("table") => output::table(&["NAME", "STATUS", "CONFIG FILES"], &rows),
        Some("json") => {
            let rows = rows
                .iter()
                .map(|row| json!({"Name": row[0], "Status": row[1], "ConfigFiles": row[2]}));
            println!("{}", Json::from_iter(rows));
        }
        Some(_) => bail!(usage),
    }
    Ok(0)
}

pub(super) fn version(args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt compose version [--short] [--format pretty|json]";
    let known = [
        Opt::flag("--short", None),
        Opt::value("--format", Some("-f")),
    ];
    let args = Args::parse(args, usage, &known)?;
    let version = env!("CARGO_PKG_VERSION");
    match args.get("--format") {
        Some("json") => println!("{}", json!({ "version": version })),
        None | Some("pretty") if args.has("--short") => println!("{version}"),
        None | Some("pretty") => println!("Bolt Compose version v{version}"),
        Some(_) => bail!(usage),
    }
    Ok(0)
}

impl Target<'_> {
    pub fn volumes(&self, args: Vec<String>) -> Result<i32> {
        let usage = "usage: bolt compose volumes [-q] [--format table|json|TEMPLATE]";
        let known = [
            Opt::flag("--quiet", Some("-q")),
            Opt::value("--format", None),
        ];
        let args = Args::parse(args, usage, &known)?;
        let mut engine = Engine::new(self.base);
        let names = state::owned(&mut engine, "volumes", self.project)?;
        if args.has("--quiet") {
            names.keys().for_each(|name| println!("{name}"));
            return Ok(0);
        }
        match args.get("--format") {
            None | Some("table") => {
                let rows: Vec<_> = names
                    .into_keys()
                    .map(|name| vec!["local".to_owned(), name])
                    .collect();
                output::table(&["DRIVER", "VOLUME NAME"], &rows);
            }
            Some(format) => {
                let format = Format::parse(Some(format))?;
                for name in names.keys() {
                    let volume = engine.call("GET", &format!("/volumes/{}", encode(name)), None)?;
                    println!("{}", format.render(&volume)?);
                }
            }
        }
        Ok(0)
    }

    pub fn events(&self, args: Vec<String>) -> Result<i32> {
        let usage =
            "usage: bolt compose events [--json] [--since TIME] [--until TIME] [SERVICE...]";
        let known = [
            Opt::flag("--json", None),
            Opt::value("--since", None),
            Opt::value("--until", None),
        ];
        let args = Args::parse(args, usage, &known)?;
        let services = args.names(0, usize::MAX)?;
        let filter = label_filter(&[format!("{PROJECT}={}", self.project)]);
        let mut path = format!("/events?filters={filter}");
        for (option, name) in [("--since", "since"), ("--until", "until")] {
            if let Some(time) = args.get(option) {
                path.push_str(&format!("&{name}={}", encode(&times::instant(time)?)));
            }
        }
        let mut engine = Engine::new(self.base);
        for line in BufReader::new(engine.stream(&path)?).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let event: Json = serde_json::from_str(&line).context("invalid event")?;
            let attributes = event["Actor"]["Attributes"].as_object();
            let attributes = attributes.cloned().unwrap_or_default();
            let service = attributes
                .get(SERVICE)
                .and_then(Json::as_str)
                .unwrap_or_default();
            if event["Type"] != "container"
                || !(services.is_empty() || services.iter().any(|name| name == service))
            {
                continue;
            }
            let shown: BTreeMap<&str, &str> = attributes
                .iter()
                .filter(|(key, _)| !key.starts_with("com.docker.compose."))
                .filter_map(|(key, value)| Some((key.as_str(), value.as_str()?)))
                .collect();
            let nanos = event["timeNano"].as_u64().unwrap_or(0);
            let text = if args.has("--json") {
                json!({
                    "time": times::show(nanos), "type": "container", "service": service,
                    "id": event["Actor"]["ID"], "action": event["Action"], "attributes": shown,
                })
                .to_string()
            } else {
                let shown: Vec<String> = shown.iter().map(|(k, v)| format!("{k}={v}")).collect();
                format!(
                    "{} container {} {} ({})",
                    times::show(nanos),
                    event["Action"].as_str().unwrap_or_default(),
                    event["Actor"]["ID"].as_str().unwrap_or_default(),
                    shown.join(", ")
                )
            };
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "{text}")?;
            stdout.flush()?;
        }
        Ok(0)
    }
}

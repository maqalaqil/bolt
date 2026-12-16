//! `bolt network` through the Engine API.
use super::{
    args::{Args, Opt},
    each, escape, filters, format,
    format::Format,
    show, split, Server,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};

const USAGE: &str = "usage: bolt network create|inspect|ls|rm ...";

pub(super) fn execute(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let (command, rest) = split(args, USAGE)?;
    match command.as_str() {
        "create" => create(server, rest),
        "inspect" => inspect(server, rest),
        "ls" | "list" => list(server, rest),
        "rm" | "remove" => remove(server, rest),
        _ => bail!(USAGE),
    }
}

fn network(name: &str) -> Result<String> {
    ensure!(
        !name.is_empty() && !matches!(name, "." | ".."),
        "expected a network name"
    );
    Ok(format!("networks/{}", escape(name)))
}

fn create(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt network create [--internal] [--label KEY[=VALUE]]... NAME";
    let options = [
        Opt::flag("--internal", None),
        Opt::value("--label", None),
        Opt::value("--driver", Some("-d")),
    ];
    let args = Args::parse(args, usage, &options)?;
    let name = &args.names(1, 1)?[0];
    let labels: Map<String, Value> = args
        .all("--label")
        .map(|label| {
            let (key, value) = label.split_once('=').unwrap_or((label, ""));
            (key.to_owned(), json!(value))
        })
        .collect();
    let body = json!({
        "Name": name,
        "Driver": args.get("--driver").unwrap_or("bridge"),
        "Internal": args.has("--internal"),
        "Labels": labels,
    });
    let created = server.call("POST", "networks/create", Some(&body))?;
    println!("{}", created["Id"].as_str().context("no network ID")?);
    Ok(0)
}

fn inspect(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt network inspect [-f FORMAT] NETWORK [NETWORK...]";
    let args = Args::parse(args, usage, &[Opt::value("--format", Some("-f"))])?;
    let format = Format::parse(args.get("--format"))?;
    show(args.names(1, usize::MAX)?, &format, |name| {
        server.call("GET", &network(name)?, None)
    })
}

fn list(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt network ls [-q] [--filter KEY=VALUE]... [--format json|TEMPLATE]";
    let options = [
        Opt::flag("--quiet", Some("-q")),
        Opt::value("--filter", Some("-f")),
        Opt::value("--format", None),
    ];
    let args = Args::parse(args, usage, &options)?;
    args.names(0, 0)?;
    let format = Format::parse(args.get("--format"))?;
    ensure!(
        !args.has("--quiet") || matches!(format, Format::Pretty),
        "choose --quiet or --format"
    );
    let found = server.call("GET", &format!("networks{}", filters(&args)?), None)?;
    let rows = found.as_array().context("expected a list of networks")?;
    if !matches!(format, Format::Pretty) {
        for row in rows {
            println!("{}", format.render(row)?);
        }
        return Ok(0);
    }
    if !args.has("--quiet") {
        println!("{:<14} {:<24} {:<14} SCOPE", "NETWORK ID", "NAME", "DRIVER");
    }
    for row in rows {
        let text = |key: &str| format::plain(&row[key]);
        let id: String = text("Id").chars().take(12).collect();
        if args.has("--quiet") {
            println!("{id}");
        } else {
            println!(
                "{id:<14} {:<24} {:<14} {}",
                text("Name"),
                text("Driver"),
                text("Scope")
            );
        }
    }
    Ok(0)
}

fn remove(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let args = Args::parse(args, "usage: bolt network rm NETWORK [NETWORK...]", &[])?;
    each(args.names(1, usize::MAX)?, |name| {
        server.call("DELETE", &network(name)?, None)?;
        Ok(name.to_owned())
    })
}

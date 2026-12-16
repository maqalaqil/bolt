//! Docker-style commands for containers and networks on the Bolt server. Each
//! one is a single Engine API request, so the server stays the only owner of
//! container state and both interfaces always agree.
mod args;
mod attach;
mod events;
mod format;
mod networks;
mod resources;
mod session;
use crate::client::Client;
use anyhow::{bail, ensure, Context, Result};
use args::{Args, Opt};
use format::Format;
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

pub fn handles(command: &str) -> bool {
    matches!(
        command,
        "attach"
            | "inspect"
            | "start"
            | "restart"
            | "kill"
            | "wait"
            | "rename"
            | "rm"
            | "pause"
            | "unpause"
            | "update"
            | "top"
            | "stats"
            | "container"
            | "network"
            | "events"
            | "info"
            | "system"
    )
}

pub fn execute(store: &Path, command: &str, args: Vec<OsString>) -> Result<i32> {
    let args = args
        .into_iter()
        .map(|arg| arg.into_string())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| anyhow::anyhow!("arguments must be UTF-8"))?;
    run(&mut Server::new(store), command, args)
}

fn run(server: &mut Server, command: &str, args: Vec<String>) -> Result<i32> {
    match command {
        "attach" => attach::execute(server, args),
        "inspect" => inspect(server, args),
        "start" => start(server, args),
        "restart" => restart(server, args),
        "kill" => kill(server, args),
        "wait" => wait(server, args),
        "rename" => rename(server, args),
        "rm" => remove(server, args),
        "pause" => resources::pause(server, args, "pause"),
        "unpause" => resources::pause(server, args, "unpause"),
        "update" => resources::update(server, args),
        "top" => resources::top(server, args),
        "stats" => resources::stats(server, args),
        "info" => info(server, args),
        "events" => events::execute(server, args),
        "network" => networks::execute(server, args),
        "container" => {
            let usage = "usage: bolt container attach|inspect|kill|pause|prune|rename|restart|\
                         rm|start|stats|top|unpause|update|wait ...";
            let (command, rest) = split(args, usage)?;
            match command.as_str() {
                "prune" => prune(server, rest),
                "attach" | "inspect" | "kill" | "pause" | "rename" | "restart" | "rm" | "start"
                | "stats" | "top" | "unpause" | "update" | "wait" => run(server, &command, rest),
                _ => bail!(usage),
            }
        }
        "system" => {
            let usage = "usage: bolt system events|info ...";
            let (command, rest) = split(args, usage)?;
            match command.as_str() {
                "events" | "info" => run(server, &command, rest),
                _ => bail!(usage),
            }
        }
        _ => bail!("unknown command {command}"),
    }
}

fn split(args: Vec<String>, usage: &'static str) -> Result<(String, Vec<String>)> {
    let mut args = args.into_iter();
    let command = args.next().context(usage)?;
    Ok((command, args.collect()))
}

struct Server {
    client: Client,
    socket: PathBuf,
}

impl Server {
    fn new(store: &Path) -> Self {
        let socket = store.join("run/bolt.sock");
        // Waiting for a container has no deadline.
        let client = Client::new(&socket, None);
        Self { client, socket }
    }

    /// A second connection, for requests beside one that is still open.
    fn another(&self) -> Self {
        Self {
            client: Client::new(&self.socket, None),
            socket: self.socket.clone(),
        }
    }

    fn call(&mut self, method: &str, target: &str, body: Option<&Value>) -> Result<Value> {
        self.client
            .json(method, &format!("/v1.44/{target}"), body)
            .map_err(explain)
    }
}

/// Say how to start the server when nothing listens on its socket.
fn explain(error: anyhow::Error) -> anyhow::Error {
    use std::io::ErrorKind::{ConnectionRefused, NotFound};
    let stopped = error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| matches!(e.kind(), NotFound | ConnectionRefused));
    if stopped {
        return error.context(
            "the Bolt server is not running. Start it with: \
             bolt serve --socket \"${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock\"",
        );
    }
    error
}

/// Escape one path segment or query value.
fn escape(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn container(name: &str) -> Result<String> {
    ensure!(
        !name.is_empty() && !matches!(name, "." | ".."),
        "expected a container name"
    );
    Ok(format!("containers/{}", escape(name)))
}

/// Handle every name even if one fails, as Docker does. Errors go to stderr
/// and make the command exit with status 1.
fn each(names: &[String], mut act: impl FnMut(&str) -> Result<String>) -> Result<i32> {
    let mut failed = false;
    for name in names {
        match act(name) {
            Ok(line) => println!("{line}"),
            Err(e) => {
                eprintln!("bolt: {name}: {e:#}");
                failed = true;
            }
        }
    }
    Ok(i32::from(failed))
}

fn seconds(value: &str) -> Result<u64> {
    let parsed: Duration = Duration::from_secs(value.parse().context("expected whole seconds")?);
    Ok(parsed.as_secs())
}

fn inspect(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt inspect [-f FORMAT] CONTAINER [CONTAINER...]";
    let args = Args::parse(args, usage, &[Opt::value("--format", Some("-f"))])?;
    let names = args.names(1, usize::MAX)?;
    let format = Format::parse(args.get("--format"))?;
    show(names, &format, |name| {
        server.call("GET", &format!("{}/json", container(name)?), None)
    })
}

/// Print one array for all objects, or one formatted line for each.
fn show(
    names: &[String],
    format: &Format,
    mut fetch: impl FnMut(&str) -> Result<Value>,
) -> Result<i32> {
    let mut found = Vec::new();
    let mut failed = false;
    for name in names {
        match fetch(name) {
            Ok(value) => found.push(value),
            Err(e) => {
                eprintln!("bolt: {name}: {e:#}");
                failed = true;
            }
        }
    }
    let mut out = std::io::stdout().lock();
    match format {
        Format::Pretty => writeln!(out, "{}", serde_json::to_string_pretty(&found)?)?,
        _ => {
            for value in &found {
                writeln!(out, "{}", format.render(value)?)?;
            }
        }
    }
    Ok(i32::from(failed))
}

fn start(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt start CONTAINER [CONTAINER...]";
    let args = Args::parse(args, usage, &[])?;
    each(args.names(1, usize::MAX)?, |name| {
        server.call("POST", &format!("{}/start", container(name)?), None)?;
        Ok(name.to_owned())
    })
}

fn restart(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt restart [-t SECONDS] CONTAINER [CONTAINER...]";
    let args = Args::parse(args, usage, &[Opt::value("--timeout", Some("-t"))])?;
    let query = match args.get("--timeout") {
        Some(value) => format!("?t={}", seconds(value)?),
        None => String::new(),
    };
    each(args.names(1, usize::MAX)?, |name| {
        let target = format!("{}/restart{query}", container(name)?);
        server.call("POST", &target, None)?;
        Ok(name.to_owned())
    })
}

fn kill(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt kill [-s SIGNAL] CONTAINER [CONTAINER...]";
    let args = Args::parse(args, usage, &[Opt::value("--signal", Some("-s"))])?;
    let signal = escape(args.get("--signal").unwrap_or("KILL"));
    each(args.names(1, usize::MAX)?, |name| {
        let target = format!("{}/kill?signal={signal}", container(name)?);
        server.call("POST", &target, None)?;
        Ok(name.to_owned())
    })
}

fn wait(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt wait CONTAINER [CONTAINER...]";
    let args = Args::parse(args, usage, &[])?;
    each(args.names(1, usize::MAX)?, |name| {
        let target = format!("{}/wait?condition=not-running", container(name)?);
        let status = server.call("POST", &target, None)?;
        let code = status["StatusCode"].as_i64().context("no exit status")?;
        Ok(code.to_string())
    })
}

fn rename(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt rename CONTAINER NEW_NAME";
    let args = Args::parse(args, usage, &[])?;
    let [old, new] = args.names(2, 2)? else {
        bail!(usage);
    };
    let target = format!("{}/rename?name={}", container(old)?, escape(new));
    server.call("POST", &target, None)?;
    Ok(0)
}

fn remove(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt rm [-f] [-v] CONTAINER [CONTAINER...]";
    let options = [
        Opt::flag("--force", Some("-f")),
        Opt::flag("--volumes", Some("-v")),
    ];
    let args = Args::parse(args, usage, &options)?;
    let query = format!(
        "?force={}&v={}",
        u8::from(args.has("--force")),
        u8::from(args.has("--volumes"))
    );
    each(args.names(1, usize::MAX)?, |name| {
        server.call("DELETE", &format!("{}{query}", container(name)?), None)?;
        Ok(name.to_owned())
    })
}

fn prune(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt container prune -f [--filter until=AGE|label[!]=KEY[=VALUE]]...";
    let options = [
        Opt::flag("--force", Some("-f")),
        Opt::value("--filter", None),
    ];
    let args = Args::parse(args, usage, &options)?;
    args.names(0, 0)?;
    ensure!(
        args.has("--force"),
        "this removes every stopped container with its files and logs. Add -f to confirm"
    );
    let target = format!("containers/prune{}", filters(&args)?);
    let result = server.call("POST", &target, None)?;
    for id in result["ContainersDeleted"].as_array().into_iter().flatten() {
        println!("{}", id.as_str().unwrap_or_default());
    }
    Ok(0)
}

/// Docker's filter map, as the query of a request that has no other options.
fn filters(args: &Args) -> Result<String> {
    let mut map = serde_json::Map::new();
    for filter in args.all("--filter") {
        let (key, value) = match filter.split_once("!=") {
            Some(("label", value)) => ("label!", value),
            _ => filter
                .split_once('=')
                .context("expected --filter KEY=VALUE")?,
        };
        let values = map.entry(key).or_insert_with(|| json!([]));
        let values = values.as_array_mut().context("filter list")?;
        values.push(json!(value));
    }
    if map.is_empty() {
        return Ok(String::new());
    }
    let text = Value::Object(map).to_string();
    Ok(format!("?filters={}", escape(&text)))
}

fn info(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt info [-f FORMAT]";
    let args = Args::parse(args, usage, &[Opt::value("--format", Some("-f"))])?;
    args.names(0, 0)?;
    let format = Format::parse(args.get("--format"))?;
    let info = server.call("GET", "info", None)?;
    if !matches!(format, Format::Pretty) {
        println!("{}", format.render(&info)?);
        return Ok(0);
    }
    for (label, key) in [
        ("Server version", "ServerVersion"),
        ("Containers", "Containers"),
        ("  Running", "ContainersRunning"),
        ("  Stopped", "ContainersStopped"),
        ("Images", "Images"),
        ("Kernel", "KernelVersion"),
        ("Architecture", "Architecture"),
        ("CPUs", "NCPU"),
    ] {
        if !info[key].is_null() {
            println!("{label}: {}", format::plain(&info[key]));
        }
    }
    if let Some(bytes) = info["MemTotal"].as_u64() {
        println!("Memory: {} MiB", bytes >> 20);
    }
    for warning in info["Warnings"].as_array().into_iter().flatten() {
        println!("Note: {}", format::plain(warning));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_values_cannot_change_the_request() {
        assert_eq!(escape("a/b?c=d&e f%"), "a%2Fb%3Fc%3Dd%26e%20f%25");
        assert_eq!(container("../x").unwrap(), "containers/..%2Fx");
        for bad in ["", ".", ".."] {
            assert!(container(bad).is_err());
        }
    }

    #[test]
    fn filters_group_values_and_keep_exclusions_apart() {
        let usage = "usage";
        let parse = |list: &[&str]| {
            let list = list.iter().map(|s| s.to_string()).collect();
            Args::parse(list, usage, &[Opt::value("--filter", None)]).unwrap()
        };
        let args = parse(&["--filter", "label=a=1", "--filter=label=b"]);
        let expected = escape(r#"{"label":["a=1","b"]}"#);
        assert_eq!(filters(&args).unwrap(), format!("?filters={expected}"));
        let args = parse(&["--filter", "label!=keep"]);
        let expected = escape(r#"{"label!":["keep"]}"#);
        assert_eq!(filters(&args).unwrap(), format!("?filters={expected}"));
        assert_eq!(filters(&parse(&[])).unwrap(), "");
        assert!(filters(&parse(&["--filter", "label"])).is_err());
    }
}

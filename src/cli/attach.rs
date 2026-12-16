//! `bolt attach`: the streams of a running container in this terminal.
use super::{
    args::{Args, Opt},
    container, explain,
    session::{self, Ending, Event, Session},
    Server,
};
use anyhow::{ensure, Context, Result};

const USAGE: &str = "usage: bolt attach [--no-stdin] [--sig-proxy=false] \
                     [--detach-keys KEYS] CONTAINER";

pub(super) fn execute(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let options = [
        Opt::flag("--no-stdin", None),
        Opt::value("--sig-proxy", None),
        Opt::value("--detach-keys", None),
    ];
    let args = Args::parse(args, USAGE, &options)?;
    let name = &args.names(1, 1)?[0];
    let keys = args.get("--detach-keys").unwrap_or("ctrl-p,ctrl-q");
    let detach = session::detach_keys(keys)?;
    let proxy = match args.get("--sig-proxy") {
        None | Some("true") => true,
        Some("false") => false,
        Some(_) => anyhow::bail!("--sig-proxy needs true or false"),
    };
    let state = server.call("GET", &format!("{}/json", container(name)?), None)?;
    ensure!(
        state["State"]["Running"] == true,
        "container {name} is not running. Start it first"
    );
    let id = state["Id"].as_str().context("no container ID")?;
    let target = container(id)?;
    let tty = state["Config"]["Tty"] == true;
    let input = state["Config"]["OpenStdin"] == true && !args.has("--no-stdin");
    if tty && input {
        session::check_terminal()?;
    }
    // Wait on a connection of its own from before the attach. A container
    // that removes itself leaves no other trace of its exit status.
    let mut waiter = server.another();
    let mut reply = waiter
        .client
        .send("POST", &format!("/v1.44/{target}/wait"), None)
        .map_err(explain)?
        .success()?;
    let query = format!("stream=1&stdin={}&stdout=1&stderr=1", u8::from(input));
    let (stream, early) = server
        .client
        .upgrade(&format!("/v1.44/{target}/attach?{query}"), None)
        .map_err(explain)?;
    let session = Session {
        stream,
        early,
        tty,
        input,
        detach,
        proxy,
    };
    let mut control = server.another();
    let ending = session::run(session, |event| {
        let request = match event {
            Event::Resize([rows, columns]) => format!("{target}/resize?h={rows}&w={columns}"),
            Event::Signal(signal) => format!("{target}/kill?signal={signal}"),
        };
        // The container can exit at any time. The stream then ends by itself.
        let _ = control.call("POST", &request, None);
        Ok(())
    })?;
    match ending {
        Ending::Detached => {
            eprintln!("\r\nread escape sequence");
            Ok(0)
        }
        Ending::Signal(signal) => Ok(128 + signal),
        Ending::Closed => {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut reply, &mut text)?;
            let status: serde_json::Value =
                serde_json::from_str(&text).context("reading the exit status")?;
            let code = status["StatusCode"].as_i64().context("no exit status")?;
            Ok(i32::try_from(code)?)
        }
    }
}

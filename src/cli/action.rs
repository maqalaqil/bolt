//! Confirmed, single-target operations for Desktop. Keep the normal CLI's
//! multi-name commands separate so a malformed request cannot fall back to them.
use super::{
    args::{Args, Opt},
    list,
};
use crate::client::Client;
use anyhow::{ensure, Result};
use serde_json::json;
use std::{path::Path, time::Duration};

const CHECK: Duration = Duration::from_secs(5);
// StopTimeout may be 600 seconds. Allow time for the subsequent launch.
const CHANGE: Duration = Duration::from_secs(630);

struct Action<'a> {
    verb: &'a str,
    id: &'a str,
    state: &'a str,
    auto_remove: bool,
}

impl<'a> Action<'a> {
    fn parse(args: &'a Args) -> Result<Self> {
        let names = args.names(2, 2)?;
        let (verb, id) = (names[0].as_str(), names[1].as_str());
        list::check_id(id)?;
        ensure!(
            args.all("--state").count() == 1,
            "supply one expected state with --state"
        );
        let state = args.get("--state").unwrap_or_default();
        let auto_remove = args.has("--auto-remove");
        ensure!(
            matches!(
                (verb, state, auto_remove),
                ("start", "created" | "exited", _)
                    | ("stop", "running" | "restarting", _)
                    | ("restart", "running", false)
            ),
            "expected start on created or exited, stop on running or restarting, or restart on a retained running container"
        );
        Ok(Self {
            verb,
            id,
            state,
            auto_remove,
        })
    }

    fn submit(&self, client: &mut Client) -> Result<&'static str> {
        list::require_bolt(|path| client.json("GET", path, None))?;
        let base = format!("/v1.44/containers/{}", self.id);
        client.require_connection(CHECK)?;
        let data = client.json("GET", &format!("{base}/json"), None)?;
        if data["Id"] != self.id
            || data["State"]["Status"] != self.state
            || data["HostConfig"]["AutoRemove"] != self.auto_remove
        {
            return Ok("changed");
        }
        // Do not retry. Even a failed read may follow an accepted POST.
        client.require_connection(CHANGE)?;
        let reply = client.send("POST", &format!("{base}/{}", self.verb), None);
        Ok(match reply.map(|r| r.status()) {
            Ok(204) => "accepted",
            Ok(304) if self.verb != "restart" => "already",
            Ok(404) => "gone",
            Ok(409) => "conflict",
            Ok(400..=599) => "failed",
            _ => "unknown",
        })
    }
}

fn parse(args: Vec<String>) -> Result<Args> {
    Args::parse(
        args,
        "usage: bolt container action [--wsl] [--auto-remove] --state STATE start|stop|restart ID",
        &[
            Opt::flag("--wsl", None),
            Opt::flag("--auto-remove", None),
            Opt::value("--state", None),
        ],
    )
}

pub(super) fn execute(local: &Path, args: Vec<String>) -> Result<i32> {
    let args = parse(args)?;
    let action = Action::parse(&args)?;
    let mut client = Client::new(list::endpoint(local, &args), Some(CHECK));
    // A preflight error has not sent a mutation. Never print raw server errors.
    let result = action.submit(&mut client).unwrap_or("unavailable");
    println!(
        "{}",
        json!({"id":action.id, "action":action.verb, "result":result})
    );
    Ok(i32::from(!matches!(result, "accepted" | "already")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        thread,
    };

    #[test]
    fn rejects_unsafe_targets_and_incompatible_states() {
        let id = "a".repeat(64);
        for request in [
            "start ID",
            "stop name --state running",
            "start ID --state running",
            "start ID --state exited --state created",
            "restart ID --state running --auto-remove",
            "stop ID --state paused",
            "stop ID ID --state running",
            "kill ID --state running",
            "start ID --state created --socket /other",
        ] {
            let argv = request
                .replace("ID", &id)
                .split_whitespace()
                .map(str::to_owned)
                .collect();
            assert!(
                parse(argv)
                    .and_then(|args| Action::parse(&args).map(|_| ()))
                    .is_err(),
                "{request}"
            );
        }
        let args = parse(vec!["--wsl".into()]).unwrap();
        assert_eq!(
            list::endpoint(Path::new("/unused"), &args),
            Path::new("/mnt/wsl/bolt/docker.sock")
        );
    }

    #[test]
    fn validates_before_post_and_never_retries_a_lost_response() {
        let id = "b".repeat(64);
        for (index, (state, auto, status, expected)) in [
            ("created", false, 0, "changed"),
            ("running", true, 0, "changed"),
            ("running", false, 204, "accepted"),
            ("running", false, 304, "already"),
            ("running", false, 404, "gone"),
            ("running", false, 409, "conflict"),
            ("running", false, 500, "failed"),
            ("running", false, 0, "unknown"),
        ]
        .into_iter()
        .enumerate()
        {
            let path =
                std::env::temp_dir().join(format!("bolt-act-{}-{index}", std::process::id()));
            let socket = UnixListener::bind(&path).unwrap();
            let inspect =
                json!({"Id":id, "State":{"Status":state}, "HostConfig":{"AutoRemove":auto}});
            let base = format!("/v1.44/containers/{id}");
            let thread = thread::spawn(move || {
                let mut stream = BufReader::new(socket.accept().unwrap().0);
                stream.get_ref().set_read_timeout(Some(CHECK)).unwrap();
                let request = |stream: &mut BufReader<std::os::unix::net::UnixStream>| {
                    let mut first = String::new();
                    stream.read_line(&mut first).unwrap();
                    if !first.is_empty() {
                        loop {
                            let mut line = String::new();
                            assert_ne!(stream.read_line(&mut line).unwrap(), 0);
                            if line == "\r\n" {
                                break;
                            }
                        }
                    }
                    first
                };
                for (route, body) in [
                    (
                        "/v1.44/version".to_owned(),
                        json!({"Platform":{"Name":"Bolt"}, "BoltVersion":"test"}),
                    ),
                    (format!("{base}/json"), inspect),
                ] {
                    assert_eq!(request(&mut stream), format!("GET {route} HTTP/1.1\r\n"));
                    let text = body.to_string();
                    write!(
                        stream.get_mut(),
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{text}",
                        text.len()
                    )
                    .unwrap();
                }
                if expected == "changed" {
                    assert!(request(&mut stream).is_empty());
                } else {
                    assert_eq!(
                        request(&mut stream),
                        format!("POST {base}/stop HTTP/1.1\r\n")
                    );
                    if status != 0 {
                        write!(
                            stream.get_mut(),
                            "HTTP/1.1 {status} reply\r\nContent-Length: 0\r\n\r\n"
                        )
                        .unwrap();
                    }
                }
            });
            let action = Action {
                verb: "stop",
                id: &id,
                state: "running",
                auto_remove: false,
            };
            let outcome = action.submit(&mut Client::new(&path, Some(CHECK)));
            thread.join().unwrap();
            std::fs::remove_file(path).unwrap();
            assert_eq!(outcome.unwrap(), expected);
        }
    }
}

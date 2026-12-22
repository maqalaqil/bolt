//! Docker-style `bolt` commands against a live `bolt serve`, created through
//! the API: BOLT_TEST_ROOTFS=/path/alpine.tgz cargo test --test cli -- --ignored
#[path = "common/tty.rs"]
mod tty;
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    thread::sleep,
    time::Duration,
};

struct Server {
    base: PathBuf,
    process: Option<Child>,
}

impl Server {
    fn new(name: &str) -> Self {
        let base = env::temp_dir().join(format!("bolt-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
        Self {
            base,
            process: None,
        }
    }

    fn start(name: &str) -> Self {
        let mut server = Self::new(name);
        let rootfs = env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
        let out = server
            .command(&["import", "test:alpine"])
            .arg(rootfs)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let run = server.base.join("run");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&run)
            .unwrap();
        let socket = run.join("bolt.sock");
        let process = server
            .command(&["serve", "--socket"])
            .arg(&socket)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        server.process = Some(process);
        for _ in 0..500 {
            if UnixStream::connect(&socket).is_ok() {
                return server;
            }
            sleep(Duration::from_millis(10));
        }
        panic!("the server did not start");
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command.args(args).env("BOLT_HOME", &self.base);
        command
    }

    fn bolt(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.bolt(args);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn create(&self, name: &str, command: &[&str]) {
        self.create_with(name, command, json!({}));
    }

    fn create_with(&self, name: &str, command: &[&str], options: Value) {
        let mut body = json!({
            "Image": "test:alpine", "Cmd": command, "HostConfig": {"NetworkMode": "none"}
        });
        for (key, value) in options.as_object().unwrap() {
            body[key] = value.clone();
        }
        let body = body.to_string();
        let mut stream = UnixStream::connect(self.base.join("run/bolt.sock")).unwrap();
        write!(
            stream,
            "POST /v1.44/containers/create?name={name} HTTP/1.1\r\nHost: x\r\n\
             Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 201"), "{reply}");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut process) = self.process.take() {
            // SAFETY: the unreaped child owns this PID.
            unsafe { libc::kill(process.id() as i32, libc::SIGTERM) };
            let _ = process.wait();
        }
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn manages_the_whole_life_of_a_container() {
    let server = Server::start("cli-life");
    server.create("web", &["/bin/sh", "-c", "echo api-example; exit 7"]);
    server.create("idle", &["/bin/sleep", "300"]);
    let status = |name| server.ok(&["inspect", "-f", "{{.State.Status}}", name]);
    assert_eq!(status("web").trim(), "created");

    assert_eq!(server.ok(&["start", "web", "idle"]), "web\nidle\n");
    assert_eq!(server.ok(&["wait", "web"]), "7\n");
    assert_eq!(status("idle").trim(), "running");
    let full: Value = serde_json::from_str(&server.ok(&["inspect", "web", "idle"])).unwrap();
    assert_eq!(full[0]["State"]["ExitCode"], 7);
    assert_eq!(full.as_array().unwrap().len(), 2);
    let active = server.ok(&["container", "ls"]);
    assert!(active.contains("\tidle\t"));
    assert!(!active.contains("\tweb\t"));
    let rows: Value =
        serde_json::from_str(&server.ok(&["container", "ls", "-a", "--json"])).unwrap();
    let all = rows.as_array().unwrap();
    assert_eq!(all.len(), 2);
    let web = all.iter().find(|row| row["name"] == "web").unwrap();
    assert_eq!(web["state"], "exited");
    assert_eq!(web["id"], full[0]["Id"]);
    assert!(!rows.to_string().contains("exit 7"));

    server.ok(&["rename", "web", "site"]);
    assert_eq!(status("site").trim(), "exited");
    // A rename must not redirect a snapshot or require a new name.
    let api_id = web["id"].as_str().unwrap();
    let summary: Value =
        serde_json::from_str(&server.ok(&["container", "status", api_id])).unwrap();
    assert_eq!(summary["id"], api_id);
    assert_eq!(summary["state"], "exited");
    assert_eq!(summary["exit_code"], 7);
    assert!(!summary.to_string().contains("api-example"));
    let logs: Value =
        serde_json::from_str(&server.ok(&["container", "logs", "--json", api_id])).unwrap();
    assert_eq!(logs["id"], api_id);
    assert_eq!(logs["text"], "api-example\n");
    assert_eq!(logs["truncated"], false);
    assert!(!server.bolt(&["container", "logs", "site"]).status.success());
    let pid = || server.ok(&["inspect", "--format={{.State.Pid}}", "idle"]);
    let before = pid();
    assert_eq!(server.ok(&["restart", "-t", "0", "idle"]), "idle\n");
    assert_ne!(before, pid());

    // One bad name does not stop the others, and the status reports it.
    let out = server.bolt(&["kill", "-s", "KILL", "missing", "idle"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(out.stdout, b"idle\n");
    assert!(String::from_utf8_lossy(&out.stderr).contains("missing"));
    assert_eq!(server.ok(&["wait", "idle"]), "137\n");

    server.ok(&["start", "idle"]);
    assert_eq!(server.bolt(&["rm", "idle"]).status.code(), Some(1));
    assert_eq!(server.ok(&["rm", "-fv", "idle"]), "idle\n");
    let out = server.bolt(&["container", "prune"]);
    assert_eq!(out.status.code(), Some(125), "pruned without -f: {out:?}");
    assert_eq!(server.ok(&["container", "prune", "-f"]).lines().count(), 1);
    assert_eq!(server.ok(&["info", "-f", "{{.Containers}}"]), "0\n");
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn desktop_actions_follow_one_api_id_and_refuse_stale_targets() {
    let server = Server::start("cli-action");
    server.create_with("runner", &["/bin/sleep", "300"], json!({"StopTimeout":1}));
    let inspect = |field| server.ok(&["inspect", "-f", field, "runner"]);
    let identity = inspect("{{.Id}}");
    let id = identity.trim();
    let request = |expected, action, state| {
        let out = server.bolt(&["container", "action", "--state", state, action, id]);
        assert_eq!(out.status.success(), expected == "accepted", "{out:?}");
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result, json!({"id":id,"action":action,"result":expected}));
    };
    request("accepted", "start", "created");
    let before = inspect("{{.State.StartedAt}}");
    request("changed", "start", "created");
    assert_eq!(inspect("{{.State.StartedAt}}"), before);
    request("accepted", "restart", "running");
    assert_ne!(inspect("{{.State.StartedAt}}"), before);
    request("accepted", "stop", "running");
    assert_eq!(inspect("{{.State.Status}}").trim(), "exited");
    server.ok(&["rename", "runner", "previous"]);
    server.create("runner", &["/bin/sleep", "300"]);
    request("accepted", "start", "exited");
    assert_eq!(inspect("{{.State.Status}}").trim(), "created");
    server.ok(&["rm", "-f", "previous"]);
    request("unavailable", "start", "created");
    assert_eq!(inspect("{{.State.Status}}").trim(), "created");
    server.ok(&["rm", "runner"]);
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn lists_networks_and_streams_events() {
    let server = Server::start("cli-net");
    let mut events = server
        .command(&[
            "events",
            "--since",
            "0",
            "--format",
            "{{.Action}} {{.Type}}",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    server.create("job", &["/bin/true"]);
    server.ok(&["start", "job"]);
    server.ok(&["wait", "job"]);
    let mut lines = BufReader::new(events.stdout.take().unwrap()).lines();
    for expected in ["create container", "start container", "die container"] {
        assert_eq!(lines.next().unwrap().unwrap(), expected);
    }
    events.kill().unwrap();
    events.wait().unwrap();

    assert!(server.ok(&["network", "ls"]).contains("NETWORK ID"));
    let args = [
        "network",
        "create",
        "--internal",
        "--label",
        "team=a",
        "back",
    ];
    let id = server.ok(&args);
    let listed = server.ok(&["network", "ls", "-q", "--filter", "label=team=a"]);
    assert_eq!(listed.trim(), &id[..12]);
    let driver = server.ok(&["network", "inspect", "-f", "{{.Driver}}", "back"]);
    assert_eq!(driver, "bridge\n");
    assert_eq!(server.ok(&["network", "rm", "back"]), "back\n");
    assert_eq!(
        server.bolt(&["network", "rm", "back"]).status.code(),
        Some(1)
    );
}

#[test]
fn explains_a_stopped_server_and_bad_usage() {
    let server = Server::new("cli-stopped");
    let out = server.bolt(&["info"]);
    assert_eq!(out.status.code(), Some(125), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("bolt serve --socket"));
    for args in [
        &["rm"][..],
        &["rm", "--all", "x"],
        &["rename", "x"],
        &["inspect", "-f", "{{range .}}", "x"],
        &["restart", "-t", "soon", "x"],
        &["network"],
        &["network", "connect", "a", "b"],
        &["container", "ls"],
        &["container", "ls", "--socket", "/elsewhere"],
        &["system", "prune"],
    ] {
        let out = server.bolt(args);
        assert_eq!(out.status.code(), Some(125), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{args:?}: {out:?}");
    }
}

fn signal(process: &Child, number: i32) {
    // SAFETY: the unreaped child owns this PID.
    unsafe { libc::kill(process.id() as i32, number) };
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn attach_connects_pipes_and_keeps_the_exit_status() {
    let server = Server::start("cli-attach");
    let options = json!({"OpenStdin": true, "StdinOnce": true, "AttachStdin": true,
                         "HostConfig": {"NetworkMode": "none", "AutoRemove": true}});
    let script = "cat; echo done >&2; exit 7";
    server.create_with("copy", &["/bin/sh", "-c", script], options);
    server.ok(&["start", "copy"]);
    // More than any buffer on the way holds, so both directions must move.
    let data: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let mut client = server
        .command(&["attach", "copy"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = client.stdin.take().unwrap();
    let sent = data.clone();
    let writer = std::thread::spawn(move || input.write_all(&sent).unwrap());
    let out = client.wait_with_output().unwrap();
    writer.join().unwrap();
    assert_eq!(out.status.code(), Some(7), "{:?}", out.stderr);
    assert!(out.stdout == data, "{} of {}", out.stdout.len(), data.len());
    assert_eq!(out.stderr, b"done\n");

    // Signals reach the container, or end only the client.
    let script = "trap 'echo caught; exit 3' TERM; echo ready; while :; do sleep 0.05; done";
    for (options, code) in [(&[][..], 3), (&["--sig-proxy=false"][..], 143)] {
        server.create("loop", &["/bin/sh", "-c", script]);
        server.ok(&["start", "loop"]);
        let mut command = server.command(&["attach"]);
        let mut client = command.args(options).arg("loop").spawn().unwrap();
        sleep(Duration::from_millis(500));
        signal(&client, libc::SIGTERM);
        assert_eq!(client.wait().unwrap().code(), Some(code));
        let state = server.ok(&["inspect", "-f", "{{.State.Running}}", "loop"]);
        assert_eq!(state, format!("{}\n", code == 143));
        server.ok(&["rm", "-f", "loop"]);
    }
    let out = server.bolt(&["attach", "missing"]);
    assert_eq!(out.status.code(), Some(125), "{out:?}");
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn attach_uses_the_terminal_and_detaches() {
    let server = Server::start("cli-attach-tty");
    let options = json!({"Tty": true, "OpenStdin": true, "AttachStdin": true,
                         "Env": ["PS1=ready>"]});
    server.create_with("shell", &["/bin/sh"], options);
    server.ok(&["start", "shell"]);
    let (mut master, slave) = tty::pty();
    let before = tty::attributes(&slave);
    let attach = |slave: &fs::File| {
        tty::Client::interactive(&mut server.command(&["attach", "shell"]), slave)
    };

    let mut client = attach(&slave);
    master.write_all(b"\n").unwrap();
    tty::read_until(&mut master, "ready>");
    master.write_all(b"stty size\n").unwrap();
    tty::read_until(&mut master, "37 101");
    tty::resize(&master, 40, 120);
    sleep(Duration::from_millis(300));
    master.write_all(b"stty size\n").unwrap();
    tty::read_until(&mut master, "40 120");
    master.write_all(b"\x10\x11").unwrap();
    assert_eq!(client.wait().unwrap().code(), Some(0));
    assert_eq!(tty::attributes(&slave).c_lflag, before.c_lflag);

    // The shell goes on and a second client reaches the same one.
    let mut client = attach(&slave);
    master.write_all(b"\nexit 5\n").unwrap();
    assert_eq!(client.wait().unwrap().code(), Some(5));
    assert_eq!(tty::attributes(&slave).c_lflag, before.c_lflag);

    server.ok(&["rm", "shell"]);
}

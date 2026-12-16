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
    server.create("web", &["/bin/sh", "-c", "exit 7"]);
    server.create("idle", &["/bin/sleep", "300"]);
    let status = |name| server.ok(&["inspect", "-f", "{{.State.Status}}", name]);
    assert_eq!(status("web").trim(), "created");

    assert_eq!(server.ok(&["start", "web", "idle"]), "web\nidle\n");
    assert_eq!(server.ok(&["wait", "web"]), "7\n");
    assert_eq!(status("idle").trim(), "running");
    let full: Value = serde_json::from_str(&server.ok(&["inspect", "web", "idle"])).unwrap();
    assert_eq!(full[0]["State"]["ExitCode"], 7);
    assert_eq!(full.as_array().unwrap().len(), 2);

    server.ok(&["rename", "web", "site"]);
    assert_eq!(status("site").trim(), "exited");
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
fn explains_a_server_that_cannot_start_and_bad_usage() {
    let server = Server::new("cli-stopped");
    fs::write(server.base.join("containers"), "").unwrap();
    let out = server.bolt(&["info"]);
    assert_eq!(out.status.code(), Some(125), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("the server did not start"));
    for args in [
        &["rm"][..],
        &["rm", "--all", "x"],
        &["rename", "x"],
        &["inspect", "-f", "{{range .}}", "x"],
        &["restart", "-t", "soon", "x"],
        &["network"],
        &["network", "connect", "a", "b"],
        &["container", "ls"],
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

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn copies_files_both_ways() {
    let server = Server::start("cli-copy");
    let script = "mkdir -p /data/sub; echo one >/data/a; echo two >/data/sub/b; \
                  ln -s a /data/link; chmod 555 /data/sub; echo ready; exec sleep 300";
    server.create("box", &["/bin/sh", "-ec", script]);
    server.ok(&["start", "box"]);
    for _ in 0..500 {
        if server.ok(&["diff", "box"]).contains("A /data/sub/b") {
            break;
        }
        sleep(Duration::from_millis(10));
    }
    let changes = server.ok(&["diff", "box"]);
    assert!(changes.contains("A /data/link\n"), "{changes}");

    let local = server.base.join("local");
    fs::create_dir(&local).unwrap();
    let at = |name: &str| local.join(name).to_str().unwrap().to_owned();
    let read = |name: &str| fs::read_to_string(local.join(name)).unwrap();
    // Into a directory, to a new name, and only the content.
    server.ok(&["cp", "box:/data/a", &at("")]);
    server.ok(&["cp", "box:data", &at("new")]);
    fs::create_dir(local.join("flat")).unwrap();
    server.ok(&["cp", "box:/data/.", &at("flat")]);
    server.ok(&["cp", "-L", "box:/data/link", &at("followed")]);
    assert_eq!(read("a"), "one\n");
    assert_eq!(read("new/sub/b"), "two\n");
    assert_eq!(read("flat/sub/b"), "two\n");
    assert_eq!(read("followed"), "one\n");
    let link = fs::read_link(local.join("flat/link")).unwrap();
    assert_eq!(link.to_str(), Some("a"));
    let mode = std::os::unix::fs::PermissionsExt::mode;
    let meta = fs::metadata(local.join("new/sub")).unwrap();
    assert_eq!(mode(&meta.permissions()) & 0o777, 0o555);

    let out = server.bolt(&["cp", "box:/data", &at("a")]);
    assert_eq!(out.status.code(), Some(125), "{out:?}");
    assert_eq!(read("a"), "one\n", "a refused copy changes nothing");
    let out = server.bolt(&["cp", "box:/missing", &at("")]);
    assert_eq!(out.status.code(), Some(125), "{out:?}");

    // Back under a new name, over a file, and into a directory.
    server.ok(&["cp", &at("new"), "box:/srv/back"]);
    fs::write(local.join("a"), vec![b'x'; 3_000_000]).unwrap();
    server.ok(&["cp", &at("a"), "box:/data/a"]);
    server.ok(&["cp", &at("a"), "box:/srv"]);
    for (path, size) in [
        ("/data/a", 3_000_000),
        ("/srv/a", 3_000_000),
        ("/srv/back/sub/b", 4),
    ] {
        let data = server.bolt(&["cp", &format!("box:{path}"), "-"]);
        assert!(data.status.success(), "{:?}", data.stderr);
        let mut archive = tar::Archive::new(&data.stdout[..]);
        let entry = archive.entries().unwrap().next().unwrap().unwrap();
        assert_eq!(entry.size(), size, "{path}");
        assert_eq!(entry.header().uid().unwrap(), 0, "{path}");
    }
    let out = server.bolt(&["cp", &at("a"), "box:/none/there"]);
    assert_eq!(out.status.code(), Some(125), "{out:?}");
    let out = server.bolt(&["cp", &at("new"), "box:/data/a"]);
    assert_eq!(out.status.code(), Some(125), "{out:?}");

    // An archive from one copy is the input of another.
    let saved = server.bolt(&["cp", "box:/data/sub", "-"]).stdout;
    let mut command = server.command(&["cp", "-", "box:/srv"]);
    let mut client = command.stdin(Stdio::piped()).spawn().unwrap();
    client.stdin.take().unwrap().write_all(&saved).unwrap();
    assert!(client.wait().unwrap().success());
    server.ok(&["cp", "box:/srv/sub/b", &at("again")]);
    assert_eq!(read("again"), "two\n");

    server.ok(&["export", "-o", &at("all.tar"), "box"]);
    let mut archive = tar::Archive::new(fs::File::open(local.join("all.tar")).unwrap());
    let found = archive.entries().unwrap().any(|entry| {
        let entry = entry.unwrap();
        let path = entry.path().unwrap().into_owned();
        path.ends_with("data/sub/b")
    });
    assert!(found);
    // Let the cleanup remove the read-only directories.
    for name in ["new/sub", "flat/sub"] {
        let writable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        fs::set_permissions(local.join(name), writable).unwrap();
    }
}

//! Which host directories clients of the API can mount, and who decides it.
#![cfg(target_os = "linux")]
#[path = "../src/handover.rs"]
#[allow(dead_code)]
mod handover;

use serde_json::{json, Value};
use std::{
    env,
    fs::{self, File},
    io::{Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(15);

/// A store and, beside it, a directory of the host.
struct Host {
    base: PathBuf,
    server: Option<Child>,
}

impl Host {
    fn new(name: &str) -> Self {
        let base = env::temp_dir().join(format!("bolt-binds-{name}-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        fs::create_dir(base.join("store")).unwrap();
        fs::create_dir(base.join("work")).unwrap();
        fs::write(base.join("work/input"), "from the host").unwrap();
        let mut host = Self { base, server: None };
        let rootfs = env::var("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
        host.bolt(&["import", "demo", &rootfs]);
        host.serve(&[]);
        host
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command.env("BOLT_HOME", self.base.join("store")).args(args);
        command.stdin(Stdio::null());
        command
    }

    fn bolt(&self, args: &[&str]) -> String {
        let output = self.command(args).output().unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}: {error}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn socket(&self) -> PathBuf {
        self.base.join("store/run/bolt.sock")
    }

    /// Replace the server. The store stays.
    fn serve(&mut self, options: &[&str]) {
        self.stop();
        let args: Vec<_> = ["serve"].iter().chain(options).copied().collect();
        self.server = Some(self.command(&args).spawn().unwrap());
        let deadline = Instant::now() + TIMEOUT;
        while UnixStream::connect(self.socket()).is_err() {
            assert!(Instant::now() < deadline, "the server does not listen");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn stop(&mut self) {
        if let Some(mut server) = self.server.take() {
            // SAFETY: the unreaped child still owns its process ID.
            unsafe { libc::kill(server.id() as i32, libc::SIGTERM) };
            server.wait().unwrap();
        }
    }

    fn work(&self) -> PathBuf {
        self.base.join("work")
    }

    fn call(&self, method: &str, path: &str, body: &Value, files: &[OwnedFd]) -> (u16, String) {
        let mut stream = UnixStream::connect(self.socket()).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        let request = format!(
            "{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let sent = handover::send(&stream, request.as_bytes(), files).unwrap();
        stream.write_all(&request.as_bytes()[sent..]).unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        (reply[9..12].parse().unwrap(), reply)
    }

    fn create(&self, source: &Path, read_only: bool, files: &[OwnedFd]) -> (u16, String) {
        let script = if read_only {
            "cat /data/input"
        } else {
            "echo changed > /data/output"
        };
        let body = json!({
            "Image": "demo", "Cmd": ["/bin/sh", "-c", script],
            "HostConfig": {"NetworkMode": "none", "Mounts": [{
                "Type": "bind", "Source": source, "Target": "/data", "ReadOnly": read_only
            }]}
        });
        self.call("POST", "/containers/create", &body, files)
    }

    fn start(&self, id: &str) -> (u16, String) {
        self.call(
            "POST",
            &format!("/containers/{id}/start"),
            &Value::Null,
            &[],
        )
    }

    /// Run a created container to its end.
    fn finish(&self, id: &str) {
        let (status, reply) = self.start(id);
        assert_eq!(status, 204, "{reply}");
        let path = format!("/containers/{id}/wait");
        let (status, reply) = self.call("POST", &path, &Value::Null, &[]);
        assert!(
            status == 200 && reply.contains("\"StatusCode\":0"),
            "{reply}"
        );
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop();
        let _ = self
            .command(&["unshare", "rm", "-rf", "store"])
            .current_dir(&self.base)
            .status();
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn id((status, reply): (u16, String)) -> String {
    assert_eq!(status, 201, "{reply}");
    let body: Value = serde_json::from_str(reply.split_once("\r\n\r\n").unwrap().1).unwrap();
    body["Id"].as_str().unwrap().to_owned()
}

fn refused((status, reply): (u16, String), reason: &str) {
    assert!(
        (400..500).contains(&status) && reply.contains(reason),
        "{reply}"
    );
}

/// What a native command sends along for these paths.
fn shown(paths: &[&Path]) -> Vec<OwnedFd> {
    let mut files = vec![handover::namespace().unwrap().into()];
    files.extend(paths.iter().map(|path| File::open(path).unwrap().into()));
    files
}

#[test]
#[ignore = "requires Linux user namespaces and BOLT_TEST_ROOTFS"]
fn docker_clients_mount_only_what_the_owner_allowed() {
    let mut host = Host::new("allowed");
    let work = host.work();
    let path = work.to_str().unwrap();
    let command = |option| format!("with: bolt bind allow {option}{path}\"");
    refused(host.create(&work, true, &[]), &command("--ro "));
    refused(host.create(&work, false, &[]), &command(""));
    // A path that does not exist gives the same answer.
    refused(
        host.create(&work.join("missing"), true, &[]),
        "bolt bind allow",
    );

    host.bolt(&["bind", "allow", "--ro", path]);
    assert_eq!(host.bolt(&["bind", "ls"]), format!("ro {path}\n"));
    let reader = id(host.create(&work, true, &[]));
    host.finish(&reader);
    refused(host.create(&work, false, &[]), &command(""));
    refused(host.create(&host.base, true, &[]), "bolt bind allow");

    host.bolt(&["bind", "allow", path]);
    host.finish(&id(host.create(&work, false, &[])));
    assert_eq!(fs::read(work.join("output")).unwrap(), b"changed\n");

    // Withdrawing it also holds for containers that exist already.
    host.bolt(&["bind", "rm", path]);
    refused(host.start(&reader), "bolt bind allow");
    host.serve(&[]);
    refused(host.start(&reader), "bolt bind allow");
    for path in ["store", "store/run", ""] {
        let path = host.base.join(path);
        let output = host.command(&["bind", "allow"]).arg(path).output().unwrap();
        assert!(!output.status.success());
    }
}

#[test]
#[ignore = "requires Linux user namespaces and BOLT_TEST_ROOTFS"]
fn a_native_command_shares_exactly_the_files_that_it_opened() {
    let mut host = Host::new("shown");
    let (work, other) = (host.work(), host.base.join("other"));
    fs::create_dir(&other).unwrap();
    refused(
        host.create(&work, true, &shown(&[&other])),
        "bolt bind allow",
    );
    let container = id(host.create(&work, true, &shown(&[&other, &work])));
    host.finish(&container);
    // The files are gone with their request.
    refused(host.create(&work, true, &[]), "bolt bind allow");
    let store = host.base.join("store");
    refused(host.create(&store, true, &shown(&[&store])), "store");

    // The next server remembers which directory it was.
    host.serve(&[]);
    host.finish(&container);
    fs::rename(&work, host.base.join("old")).unwrap();
    fs::create_dir(&work).unwrap();
    fs::write(work.join("input"), "another directory").unwrap();
    refused(host.start(&container), "was replaced");
    host.bolt(&["bind", "allow", "--ro", work.to_str().unwrap()]);
    host.finish(&container);
}

#[test]
#[ignore = "requires Linux user namespaces and BOLT_TEST_ROOTFS"]
fn files_from_another_user_namespace_are_refused() {
    let host = Host::new("namespace");
    let work = host.work();
    let file: OwnedFd = File::open(&work).unwrap().into();
    refused(host.create(&work, true, &[file]), "not from a container");
    // The namespace in which containers of this store run.
    let mut command = host.command(&["unshare", "sleep", "60"]);
    let mut inside = command.spawn().unwrap();
    let own = fs::read_link("/proc/self/ns/user").unwrap();
    let path = format!("/proc/{}/ns/user", inside.id());
    let deadline = Instant::now() + TIMEOUT;
    while fs::read_link(&path).is_ok_and(|found| found == own) {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    let files = File::open(&path).map(|f| vec![f.into(), File::open(&work).unwrap().into()]);
    inside.kill().unwrap();
    inside.wait().unwrap();
    refused(
        host.create(&work, true, &files.unwrap()),
        "not from a container",
    );
}

#[test]
#[ignore = "requires Linux user namespaces and BOLT_TEST_ROOTFS"]
fn a_server_with_its_own_socket_keeps_to_its_options() {
    let mut host = Host::new("explicit");
    let work = host.work();
    host.bolt(&["bind", "allow", work.to_str().unwrap()]);
    let socket = host.base.join("api.sock");
    host.serve(&["--socket", socket.to_str().unwrap()]);
    refused(host.create(&work, true, &shown(&[&work])), "--allow-bind");
}

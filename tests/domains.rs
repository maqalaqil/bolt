//! `bolt domains` in front of a live container, checked with curl:
//! BOLT_TEST_ROOTFS=/path/alpine.tgz cargo test --test domains -- --ignored
use serde_json::json;
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::UnixStream,
    },
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    thread::sleep,
    time::Duration,
};

struct Setup {
    base: PathBuf,
    processes: Vec<Child>,
}

impl Setup {
    fn start(name: &str) -> Self {
        let base = env::temp_dir().join(format!("bolt-{name}-{}", std::process::id()));
        let run = base.join("run");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&run)
            .unwrap();
        let mut setup = Self {
            base,
            processes: Vec::new(),
        };
        let rootfs = env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
        let out = setup
            .command(&["import", "test:alpine"])
            .arg(rootfs)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let socket = run.join("bolt.sock");
        let process = setup
            .command(&["serve", "--socket"])
            .arg(&socket)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        setup.processes.push(process);
        for _ in 0..500 {
            if UnixStream::connect(&socket).is_ok() {
                return setup;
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

    fn ok(&self, args: &[&str]) -> Vec<u8> {
        let out = self.command(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        out.stdout
    }

    /// A web server that reports the request head it received.
    fn web(&self, name: &str) {
        let reply = "read -r first; echo \"HTTP/1.0 200 OK\"; echo; echo \"$first\"; \
                     while read -r line && [ \"$line\" != \"$(printf '\\r')\" ]; do \
                     echo \"$line\"; done";
        let body = json!({
            "Image": "test:alpine",
            "Cmd": ["nc", "-lk", "-p", "80", "-e", "/bin/sh", "-c", reply],
            "ExposedPorts": {"80/tcp": {}},
            "Labels": {"com.docker.compose.project": "shop", "com.docker.compose.service": "web",
                       "bolt.domain": "own.name"},
            "HostConfig": {
                "NetworkMode": "bolt-loopback",
                "PortBindings": {"80/tcp": [{"HostIp": "127.0.0.1", "HostPort": ""}]}
            }
        })
        .to_string();
        let mut stream = UnixStream::connect(self.base.join("run/bolt.sock")).unwrap();
        write!(
            stream,
            "POST /v1.44/containers/create?name={name} HTTP/1.1\r\nHost: x\r\n\
             Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 201"), "{answer}");
        self.ok(&["start", name]);
    }

    /// Start the router on free ports and return them.
    fn route(&mut self) -> (u16, u16) {
        let mut process = self
            .command(&["domains", "serve", "--http", "0", "--https", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        self.processes.push(process);
        let mut port = |start: &str| {
            let line = lines.next().unwrap().unwrap();
            assert!(line.starts_with(start), "{line}");
            line.rsplit(':').next().unwrap().parse().unwrap()
        };
        (
            port("http://NAME.bolt.localhost:"),
            port("https://NAME.bolt.localhost:"),
        )
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        for mut process in self.processes.drain(..).rev() {
            // SAFETY: the unreaped child owns this PID.
            unsafe { libc::kill(process.id() as i32, libc::SIGTERM) };
            let _ = process.wait();
        }
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn curl(args: &[&str]) -> Output {
    Command::new("curl")
        .args(["--silent", "--show-error", "--max-time", "20"])
        .args(["--noproxy", "*"])
        .args(args)
        .output()
        .expect("this test needs curl")
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn containers_open_by_name_over_http_and_trusted_https() {
    let mut setup = Setup::start("domains");
    setup.web("site");
    let (http, https) = setup.route();

    let mut reply = String::new();
    for _ in 0..100 {
        // The container may still be opening its port.
        let out = curl(&["--fail", &format!("http://site.bolt.localhost:{http}/a?b")]);
        reply = String::from_utf8(out.stdout).unwrap();
        if out.status.success() && !reply.is_empty() {
            break;
        }
        sleep(Duration::from_millis(50));
    }
    assert!(reply.starts_with("GET /a?b HTTP/1.1"), "{reply}");
    assert!(reply.contains("X-Forwarded-Proto: http\r\n"), "{reply}");

    let file = setup.base.join("ca.pem");
    fs::write(&file, setup.ok(&["domains", "certificate"])).unwrap();
    let file = file.to_str().unwrap();
    let url = format!("https://web.shop.bolt.localhost:{https}/");
    let out = curl(&["--fail", "--cacert", file, &url]);
    assert!(out.status.success(), "{out:?}");
    let reply = String::from_utf8(out.stdout).unwrap();
    assert!(reply.contains("X-Forwarded-Proto: https\r\n"), "{reply}");

    // Nothing on this machine trusts the authority by itself.
    let out = curl(&[&url]);
    assert_eq!(out.status.code(), Some(60), "{out:?}");

    let out = curl(&["--fail", &format!("http://own.name.bolt.localhost:{http}/")]);
    assert!(out.status.success(), "{out:?}");

    let out = curl(&[&format!("http://none.bolt.localhost:{http}/")]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("no running container"));
    let out = curl(&[
        "--header",
        "Host: attacker.example",
        &format!("http://127.0.0.1:{http}/"),
    ]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("bolt.localhost"));

    let authority = setup.base.join("domains/authority");
    for entry in fs::read_dir(&authority).unwrap() {
        let mode = entry.unwrap().metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    // The router remembers ports, but never longer than they are right.
    let url = format!("http://site.bolt.localhost:{http}/");
    for round in 0..5 {
        setup.ok(&["rm", "-f", "site"]);
        let out = curl(&[&url]);
        let reply = String::from_utf8_lossy(&out.stdout);
        assert!(reply.contains("no running container"), "{round}: {reply}");
        setup.web("site");
        let open = (0..100).any(|_| {
            sleep(Duration::from_millis(20));
            let out = curl(&["--fail", &url]);
            out.status.success() && out.stdout.starts_with(b"GET / ")
        });
        assert!(open, "round {round}");
    }
}

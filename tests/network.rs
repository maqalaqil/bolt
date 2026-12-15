//! Exercise a rootless project bridge without relying on the public internet.
use std::{
    env, fs,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::unix::fs::{symlink, DirBuilderExt},
    path::PathBuf,
    process::Command,
    thread,
    time::{Duration, Instant},
};

struct Store(PathBuf);

impl Store {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-net-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let store = Self(path);
        let archive = env::var("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
        store.call(&["import", "demo", &archive], 0);
        store
    }

    fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bolt"));
        cmd.current_dir(&self.0)
            .env("BOLT_HOME", self.0.join("store"));
        cmd
    }

    fn call(&self, args: &[&str], code: i32) -> String {
        let out = self.cli().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if self.0.join("compose.yaml").is_file() {
            let _ = self.cli().args(["compose", "down"]).output();
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
#[ignore = "requires rootless Linux bridge support and BOLT_TEST_ROOTFS"]
fn private_route_and_disposable_resolver() {
    let s = Store::new("run");
    let tag = fs::read_to_string(s.0.join("store/tags/demo")).unwrap();
    let resolver = s.0.join("store/images").join(tag).join("etc/resolv.conf");
    // Exercise the missing-file case even if a future Alpine tar supplies it.
    if resolver.exists() {
        fs::remove_file(&resolver).unwrap();
    }
    let check = r#"
        ip addr show eth0 | grep -q 'inet '
        if ip route show | grep -q '^default'; then exit 1; fi
        grep -q '^nameserver ' /etc/resolv.conf
        if echo changed > /etc/resolv.conf; then exit 1; fi
        nslookup -type=A unknown.invalid 2>&1 | grep -q NXDOMAIN
    "#;
    s.call(
        &["run", "--network", "bridge", "demo", "sh", "-ec", check],
        0,
    );
    assert!(!resolver.exists());
    let readonly = format!("{check}\nif touch /tmp/unexpected; then exit 1; fi");
    s.call(
        &[
            "run",
            "--read-only",
            "--network=bridge",
            "demo",
            "sh",
            "-ec",
            &readonly,
        ],
        0,
    );
    assert!(!resolver.exists());

    let host = s.0.join("config");
    fs::create_dir(&host).unwrap();
    let bind = format!("{}:/etc", host.display());
    s.call(
        &["run", "--network=bridge", "-v", &bind, "demo", "true"],
        125,
    );
    assert!(!host.join("resolv.conf").exists());
    let original = host.join("resolv.conf");
    fs::write(&original, "unchanged").unwrap();
    symlink(&original, resolver).unwrap();
    s.call(&["run", "--network=bridge", "demo", "true"], 125);
    assert_eq!(fs::read_to_string(original).unwrap(), "unchanged");
}

fn server(name: &str, port: u16) -> String {
    format!(
        r#"
  {name}:
    image: demo
    read_only: true
    networks: [private]
    ports: ["127.0.0.1:{port}:8080"]
    command:
      - sh
      - -ec
      - |
        while true; do
          printf 'HTTP/1.0 200 OK\r\n\r\n{name}\n' | nc -l -p 8080 >/dev/null
        done
"#
    )
}

fn fetch(port: u16) -> Option<String> {
    let mut conn = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).ok()?;
    conn.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
    conn.write_all(b"GET / HTTP/1.0\r\n\r\n").ok()?;
    let mut response = String::new();
    conn.read_to_string(&mut response).ok()?;
    Some(
        response
            .strip_prefix("HTTP/1.0 200 OK\r\n\r\n")?
            .trim()
            .to_owned(),
    )
}

#[test]
#[ignore = "requires rootless Linux bridge support and BOLT_TEST_ROOTFS"]
fn same_port_distinct_services_discovery_exec_and_cleanup() {
    let s = Store::new("project");
    // Reserve both ports together so the kernel cannot hand us the same one twice.
    let reservations =
        ["red", "blue"].map(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap());
    let [red, blue] = reservations
        .each_ref()
        .map(|l| l.local_addr().unwrap().port());
    let yaml = format!(
        "networks: {{private: {{driver: bridge, internal: true}}}}\nservices:\n{}{}  isolated: {{image: demo, command: [sleep, '60']}}\n",
        server("red", red),
        server("blue", blue)
    );
    fs::write(s.0.join("compose.yaml"), yaml).unwrap();
    drop(reservations);
    s.call(&["compose", "up", "-d"], 0);
    let exec =
        |name: &str, script: &str| s.call(&["compose", "exec", "-T", name, "sh", "-ec", script], 0);
    let ns = |name| exec(name, "readlink /proc/self/ns/net");
    assert_ne!(ns("red"), ns("blue"));
    exec(
        "isolated",
        "test -z \"$(ip route show)\"; ! grep -q eth0: /proc/net/dev",
    );
    exec("blue", "nslookup -type=A isolated 2>&1 | grep -q NXDOMAIN");
    for (name, port, peer) in [("red", red, "blue"), ("blue", blue, "red")] {
        let deadline = Instant::now() + Duration::from_secs(5);
        while fetch(port).as_deref() != Some(name) {
            assert!(
                Instant::now() < deadline,
                "unreachable published service {name}"
            );
            thread::sleep(Duration::from_millis(30));
        }
        // Fetch by DNS name from the other service, not the host relay.
        let fetch_peer = format!(
            r#"
            for i in 1 2 3 4 5; do
              if wget -T 1 -qO - http://{name}:8080/; then exit 0; fi
              sleep .1
            done
            exit 1
        "#
        );
        assert_eq!(exec(peer, &fetch_peer).trim(), name);
    }
    s.call(&["compose", "down"], 0);
    for port in [red, blue] {
        assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
    }
}

#[test]
#[ignore = "requires slirp4netns, BOLT_TEST_ROOTFS and a local BOLT_TEST_OUTBOUND IPv4 address"]
fn outbound_requires_slirp_and_excludes_host_loopback() {
    let Ok(value) = env::var("BOLT_TEST_OUTBOUND") else {
        eprintln!("Set BOLT_TEST_OUTBOUND to run the local outbound fixture");
        return;
    };
    let ip: Ipv4Addr = value
        .parse()
        .expect("expected a local IPv4 fixture address");
    assert!(!ip.is_unspecified() && !ip.is_loopback() && !ip.is_multicast() && !ip.is_broadcast());
    let s = Store::new("outbound");
    let host = TcpListener::bind((ip, 0)).expect("BOLT_TEST_OUTBOUND must belong to this host");
    let local = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    host.set_nonblocking(true).unwrap();
    local.set_nonblocking(true).unwrap();
    let url = format!("http://{}/fixture", host.local_addr().unwrap());
    let gateway = format!(
        "http://10.0.2.2:{}/fixture",
        local.local_addr().unwrap().port()
    );

    // No server reads from a blocked endpoint. Check the listen queue as well
    // as wget's result so a connection followed by an HTTP timeout cannot pass.
    let blocked = |mode: &str, target: &str, listener: &TcpListener| {
        s.call(
            &[
                "run",
                "--network",
                mode,
                "demo",
                "sh",
                "-ec",
                r#"if wget -T 2 -qO - "$1"; then exit 42; fi"#,
                "probe",
                target,
            ],
            0,
        );
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    };
    blocked("bridge", &url, &host);
    blocked("slirp", &gateway, &local);

    thread::scope(|scope| {
        let client = scope.spawn(|| {
            s.call(
                &[
                    "run",
                    "--network",
                    "slirp",
                    "demo",
                    "wget",
                    "-T",
                    "5",
                    "-qO",
                    "-",
                    &url,
                ],
                0,
            )
        });
        while !client.is_finished() {
            let (mut stream, _) = match host.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(e) => panic!("accepting fixture request: {e}"),
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut lines = BufReader::new((&mut stream).take(4096)).lines();
            assert!(lines
                .next()
                .unwrap()
                .unwrap()
                .starts_with("GET /fixture HTTP/1."));
            assert!(lines.any(|line| line.unwrap().is_empty()));
            stream
                .write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 8\r\n\r\nfixture\n")
                .unwrap();
            break;
        }
        assert_eq!(client.join().unwrap(), "fixture\n");
    });
}

#[test]
#[ignore = "requires rootless Linux namespaces and BOLT_TEST_ROOTFS"]
fn unavailable_bridge_tools_do_not_fall_back_or_leave_listeners() {
    let store = Store::new("unavailable");
    let addr = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap();
    let empty = store.0.join("empty");
    fs::create_dir(&empty).unwrap();
    for mode in ["bridge", "slirp"] {
        let out = store
            .cli()
            .env("PATH", &empty)
            .args([
                "run",
                "--network",
                mode,
                "-p",
                &format!("{}:8080", addr.port()),
                "demo",
                "/bin/true",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(125), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("iproute2"),
            "{out:?}"
        );
        TcpListener::bind(addr).expect("setup failure leaked the host listener");
    }
    // No network helper is required for an ordinary offline job.
    let out = store
        .cli()
        .env("PATH", empty)
        .args(["run", "demo", "/bin/true"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

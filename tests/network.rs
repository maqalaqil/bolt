//! Exercise a rootless project bridge without relying on the public internet.
#[path = "common/port.rs"]
mod port;
use std::{
    env, fs,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream, UdpSocket},
    os::unix::fs::{symlink, DirBuilderExt},
    path::PathBuf,
    process::{Command, Stdio},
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
    networks:
      private:
        aliases: [alt-{name}, {name}.test]
    ports: ["127.0.0.1:{port}:8080", 8080]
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

fn loopback_port(address: &str) -> u16 {
    let addr: SocketAddrV4 = address.trim().parse().unwrap();
    assert_eq!(addr.ip(), &Ipv4Addr::LOCALHOST);
    assert_ne!(addr.port(), 0);
    addr.port()
}

fn expect_server(port: u16, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while fetch(port).as_deref() != Some(expected) {
        assert!(
            Instant::now() < deadline,
            "unreachable published service {expected}"
        );
        thread::sleep(Duration::from_millis(30));
    }
}

#[test]
#[ignore = "requires rootless Linux namespaces and BOLT_TEST_ROOTFS"]
fn simultaneous_jobs_get_distinct_loopback_ports() {
    let s = Store::new("ports");
    struct Cleanup<'a>(&'a Store);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            for name in ["alpha", "beta", "collision"] {
                let _ = self.0.cli().args(["stop", "-t", "0", name]).output();
            }
        }
    }
    let _cleanup = Cleanup(&s);
    let names = ["alpha", "beta"];
    let ports = names.map(|name| {
        let script = format!(
            r#"while true; do printf 'HTTP/1.0 200 OK\r\n\r\n{name}\n' | nc -l -p 8080 >/dev/null; done"#
        );
        s.call(
            &["run", "-d", "--name", name, "-p", "8080", "-p", "127.0.0.1::8081/tcp", "demo", "sh", "-ec", &script],
            0,
        );
        let endpoint = s.call(&["port", name, "8080/tcp"], 0);
        let second = s.call(&["port", name, "8081"], 0);
        assert_ne!(loopback_port(&endpoint), loopback_port(&second));
        assert_eq!(
            s.call(&["port", name], 0),
            format!("8080/tcp -> {endpoint}8081/tcp -> {second}")
        );
        loopback_port(&endpoint)
    });
    assert_ne!(ports[0], ports[1]);
    s.call(
        &[
            "run",
            "-d",
            "--name",
            "collision",
            "-p",
            &format!("{}:80", ports[0]),
            "demo",
            "sleep",
            "30",
        ],
        125,
    );
    for (name, port) in names.into_iter().zip(ports) {
        expect_server(port, name);
        for missing in ["9000", "0", "8080/udp", "65536"] {
            s.call(&["port", name, missing], 125);
        }
        s.call(&["stop", "-t", "0", name], 0);
        s.call(&["port", name], 125);
        assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
    }
    s.call(&["port", "../alpha", "8080"], 125);
    let out = s
        .cli()
        .args(["run", "-p", "0:8080", "demo", "echo", "ok"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"ok\n");
    loopback_port(
        std::str::from_utf8(&out.stderr)
            .unwrap()
            .strip_prefix("8080/tcp -> ")
            .unwrap(),
    );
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
    s.call(&["compose", "port", "absent", "8080"], 125);
    s.call(&["compose", "port", "isolated", "8080"], 125);
    s.call(&["compose", "port", "blue"], 125);
    s.call(&["compose", "port", "blue", "8081"], 125);
    let mut published = vec![red, blue];
    for (name, port, peer) in [("red", red, "blue"), ("blue", blue, "red")] {
        let endpoints = s.call(&["compose", "port", name, "8080"], 0);
        let ports = endpoints.lines().map(loopback_port).collect::<Vec<_>>();
        assert_eq!(ports.len(), 2);
        assert_eq!(ports[0], port);
        assert!(!published.contains(&ports[1]));
        published.push(ports[1]);
        expect_server(port, name);
        expect_server(ports[1], name);
        // Fetch by DNS name from the other service, not the host relay.
        for host in [
            name.to_owned(),
            format!("ALT-{name}"),
            format!("{name}.test"),
        ] {
            let request = format!(
                r#"
            for i in 1 2 3 4 5; do
              if wget -T 1 -qO - http://{host}:8080/; then exit 0; fi
              sleep .1
            done
            exit 1
        "#
            );
            assert_eq!(exec(peer, &request).trim(), name);
        }
    }
    s.call(&["compose", "down"], 0);
    for port in published {
        assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
    }
}

/// The kernel removes the network of a service's previous run some time after
/// it has ended. Here a process holds it open.
#[test]
#[ignore = "requires rootless Linux bridges, nsenter and BOLT_TEST_ROOTFS"]
fn a_restarted_service_is_not_hidden_by_its_previous_run() {
    let s = Store::new("previous-run");
    let free = port::hold();
    let port = free.local_addr().unwrap().port();
    let yaml = r#"
networks: {private: {driver: bridge, internal: true}}
services:
  web:
    image: demo
    networks: [private]
    ports: ["PORT:80"]
    restart: always
    command: ["sh", "-c", "nc -lk -p 80 -e echo alive & nc -l -p 81"]
  early: {image: demo, networks: [private], command: [sleep, '60']}
  late: {image: demo, networks: [private], command: [sleep, '60']}
"#;
    fs::write(
        s.0.join("compose.yaml"),
        yaml.replace("PORT", &port.to_string()),
    )
    .unwrap();
    drop(free);
    s.call(&["compose", "up", "-d"], 0);
    let exec = |name: &str, script: &str| {
        let output = s.call(&["compose", "exec", "-T", name, "sh", "-c", script], 0);
        output.trim().to_owned()
    };
    let network = || exec("web", "readlink /proc/self/ns/net");
    // A second attempt would hide a wrong answer.
    let ask = "for i in 1 2 3 4 5; do nc -w 2 web 80 </dev/null 2>&1; done; true";
    let alive = ["alive"; 5].join("\n");
    let published = || {
        (0..50).any(|_| {
            thread::sleep(Duration::from_millis(50));
            let mut reply = String::new();
            TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok_and(|mut stream| {
                stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let _ = stream.read_to_string(&mut reply);
                reply == "alive\n"
            })
        })
    };
    assert!(published());
    assert_eq!(exec("early", ask), alive);

    let before = network();
    let member = fs::read_dir("/proc").unwrap().flatten().find(|entry| {
        let link = fs::read_link(entry.path().join("ns/net"));
        link.is_ok_and(|link| link.to_str() == Some(&before))
    });
    let pid = member.unwrap().file_name().into_string().unwrap();
    let mut leftover = Command::new("nsenter")
        .args(["-t", &pid, "-U", "-n", "--preserve-credentials"])
        .args(["sh", "-c", "echo ready; exec sleep 60"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = leftover.stdout.as_mut().unwrap();
    output.read_exact(&mut [0; 6]).unwrap();

    exec("early", "echo | nc -w 1 web 81; true");
    let restarted = (0..100).any(|_| {
        thread::sleep(Duration::from_millis(100));
        let script = [
            "compose",
            "exec",
            "-T",
            "web",
            "readlink",
            "/proc/self/ns/net",
        ];
        let output = s.cli().args(script).output().unwrap();
        output.status.success() && String::from_utf8_lossy(&output.stdout).trim() != before
    });
    let reached = published();
    let replies = restarted.then(|| ["early", "late"].map(|name| exec(name, ask)));
    let _ = leftover.kill();
    let _ = leftover.wait();
    s.call(&["compose", "down"], 0);
    let replies = replies.expect("the service did not restart");
    assert_eq!(replies, [alive.clone(), alive]);
    assert!(reached, "the published port stopped working");
}

#[test]
#[ignore = "requires rootless Linux bridge support and BOLT_TEST_ROOTFS"]
fn alias_records_stay_inside_their_project() {
    let first = Store::new("aliases-a");
    let second = Store::new("aliases-b");
    let start = |s: &Store, alias: &str| {
        let yaml = format!(
            r#"
networks:
  default: {{internal: true}}
services:
  server:
    image: demo
    command: [sleep, "60"]
    networks:
      default:
        aliases: [{alias}]
  client:
    image: demo
    command: [sleep, "60"]
"#
        );
        fs::write(s.0.join("compose.yaml"), yaml).unwrap();
        s.call(&["compose", "up", "-d"], 0);
    };
    start(&first, "alpha");
    start(&second, "beta");
    for (s, local, other) in [(&first, "alpha", "beta"), (&second, "beta", "alpha")] {
        let address = s.call(
            &[
                "compose",
                "exec",
                "-T",
                "server",
                "sh",
                "-ec",
                "ip addr show eth0 | awk '/inet / {split($2, a, \"/\"); print a[1]}'",
            ],
            0,
        );
        let address: Ipv4Addr = address.trim().parse().unwrap();
        let check = format!(
            "nslookup -type=A {local} | grep -Fq '{address}'
             nslookup -type=A {other} 2>&1 | grep -q NXDOMAIN"
        );
        s.call(&["compose", "exec", "-T", "client", "sh", "-ec", &check], 0);
    }
}

/// The outer namespace has no external routes. Its default server (.53)
/// and two custom servers give distinct answers to the same question.
/// The fourth server (.56) returns SERVFAIL to exercise ordered failover.
#[test]
#[ignore = "run in the isolated DNS namespace in scripts/check-linux.sh"]
fn compose_forwards_dns_only_to_each_services_chosen_servers() {
    let marker = env::var_os("BOLT_TEST_DNS_MARKER").expect("run scripts/check-linux.sh");
    assert_eq!(
        fs::read_to_string("/etc/resolv.conf").unwrap(),
        "nameserver 192.0.2.53\n"
    );
    let s = Store::new("custom-dns");
    let servers = [53, 54, 55, 56].map(|n| {
        let socket = UdpSocket::bind((Ipv4Addr::new(192, 0, 2, n), 53)).unwrap();
        socket.set_nonblocking(true).unwrap();
        (n, socket)
    });
    let yaml = r#"
networks:
  default: {internal: false}
services:
  standard:
    image: demo
    networks:
      default: {aliases: [local.test]}
    command: [sh, -ec, 'nslookup -type=A fixture.test | grep -Fq 198.51.100.53']
  offline:
    image: demo
    network_mode: none
    depends_on: {standard: {condition: service_completed_successfully}}
    command: ["true"]
  custom:
    image: demo
    depends_on: {offline: {condition: service_completed_successfully}}
    read_only: true
    dns: 192.0.2.54
    dns_search: "."
    dns_opt: ["timeout:1"]
    command:
      - sh
      - -ec
      - |
        grep -Fxq 'nameserver 10.0.2.1' /etc/resolv.conf
        grep -Fxq 'options timeout:1' /etc/resolv.conf
        nslookup -type=A local.test | grep -Eq '10[.]0[.]2[.][0-9][0-9]'
        nslookup -type=A fixture.test | grep -Fq 198.51.100.54
  failover:
    image: demo
    depends_on: {custom: {condition: service_completed_successfully}}
    dns: [192.0.2.56, 192.0.2.55]
    command: [sh, -ec, 'nslookup -type=A fixture.test | grep -Fq 198.51.100.55']
  blocked:
    image: demo
    depends_on: {failover: {condition: service_completed_successfully}}
    dns: 192.0.2.56
    command: [sh, -ec, 'if nslookup -type=A blocked.test | grep -Fq 198.51.100.; then exit 1; fi']
"#;
    fs::write(s.0.join("compose.yaml"), yaml).unwrap();
    for args in [
        &["compose", "up"][..],
        &["compose", "up", "--exit-code-from", "blocked"],
    ] {
        let mut seen = [false; 4];
        let mut blocked = false;
        thread::scope(|scope| {
            let client = scope.spawn(|| s.call(args, 0));
            let mut wire = [0; 512];
            while !client.is_finished() {
                for (i, (n, socket)) in servers.iter().enumerate() {
                    let (size, peer) = match socket.recv_from(&mut wire) {
                        Ok(pair) => pair,
                        Err(e) if e.kind() == ErrorKind::WouldBlock => continue,
                        Err(e) => panic!("DNS fixture: {e}"),
                    };
                    let name = &wire[12..size];
                    if name.starts_with(b"\x07blocked\x04test\0") {
                        assert_eq!(*n, 56, "custom DNS fell back to server {n}");
                        blocked = true;
                    } else {
                        assert!(
                            name.starts_with(b"\x07fixture\x04test\0"),
                            "local DNS leaked to server {n}: {name:?}"
                        );
                        seen[i] = true;
                    }
                    let end = 12 + name.iter().position(|b| *b == 0).unwrap() + 5;
                    let mut reply = wire[..end].to_vec();
                    reply[2..12].copy_from_slice(&[0x81, 0x80, 0, 1, 0, 0, 0, 0, 0, 0]);
                    if *n == 56 {
                        reply[3] |= 2;
                    } else {
                        reply[7] = 1;
                        reply.extend_from_slice(&[
                            0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 198, 51, 100, *n,
                        ]);
                    }
                    socket.send_to(&reply, peer).unwrap();
                }
                thread::sleep(Duration::from_millis(2));
            }
            client.join().unwrap();
        });
        assert_eq!(seen, [true; 4]);
        assert!(blocked, "failed DNS lookup did not reach its custom server");
    }
    fs::write(marker, "passed").unwrap();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and a local BOLT_TEST_OUTBOUND IPv4 address"]
fn outbound_is_opt_in_and_excludes_host_loopback() {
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
        "http://10.0.2.1:{}/fixture",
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
#[ignore = "requires rootless Linux bridge support and BOLT_TEST_ROOTFS"]
fn networks_need_no_programs_from_the_host() {
    let store = Store::new("tools");
    let empty = store.0.join("empty");
    fs::create_dir(&empty).unwrap();
    for mode in ["none", "bridge", "slirp"] {
        let out = store
            .cli()
            .env("PATH", &empty)
            .args(["run", "--network", mode, "demo", "/bin/true"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{mode}: {out:?}");
    }
}

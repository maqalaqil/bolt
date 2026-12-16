//! Localhost publishing must stay private to each job and release its listener
//! when the job exits, even when the Docker record is kept for inspection.
use super::{docker, docker_command, read_reply, release_port, tty, Server, TIMEOUT};
use serde_json::{json, Value};
use std::{
    env,
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpStream},
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

const LOOPBACK: &str = "bolt-loopback";

fn binding(network: &str, transport: &str, ip: &str, port: &str) -> Value {
    let key = format!("8080/{transport}");
    json!({
        "Image":"demo","Cmd":["true"],"ExposedPorts":{(key.clone()):{}},
        "HostConfig":{"NetworkMode":network,"PortBindings":{(key):[{"HostIp":ip,"HostPort":port}]}}
    })
}

#[test]
fn unsafe_port_bindings_are_rejected_before_image_resolution() {
    let mut server = Server::start("port-policy");
    for body in [
        binding("none", "tcp", "127.0.0.1", "0"),
        binding("bridge", "tcp", "127.0.0.1", ""),
        binding(LOOPBACK, "udp", "127.0.0.1", "0"),
        binding(LOOPBACK, "tcp", "", ""),
        binding(LOOPBACK, "tcp", "0.0.0.0", "9999"),
        binding(LOOPBACK, "tcp", "192.0.2.1", "9999"),
        binding(LOOPBACK, "tcp", "::", "9999"),
        binding(LOOPBACK, "tcp", "127.0.0.1", "65536"),
        binding(LOOPBACK, "tcp", "127.0.0.1", "8000-8001"),
        json!({"Image":"demo","Cmd":["true"],"HostConfig":{"NetworkMode":LOOPBACK,"PublishAllPorts":true}}),
    ] {
        read_reply(
            server.request("POST", "/containers/create", &body.to_string()),
            400,
        );
    }
    assert_eq!(server.call("GET", "/containers/json?all=1", 200), json!([]));
    server.shutdown();
}

const HTTP: &str = r#"
    while true; do
        printf 'HTTP/1.0 200 OK\r\n\r\n%s\n' "$1" | nc -l -p 8080 >/dev/null
    done
"#;

fn response(endpoint: SocketAddrV4) -> Option<String> {
    let timeout = Duration::from_secs(1);
    let mut stream = TcpStream::connect_timeout(&endpoint.into(), timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    stream.write_all(b"GET / HTTP/1.0\r\n\r\n").ok()?;
    let mut result = String::new();
    stream.read_to_string(&mut result).ok()?;
    Some(
        result
            .strip_prefix("HTTP/1.0 200 OK\r\n\r\n")?
            .trim()
            .to_owned(),
    )
}

pub(super) fn wait_for_response(endpoint: SocketAddrV4, expected: &str) {
    let deadline = Instant::now() + TIMEOUT;
    while response(endpoint).as_deref() != Some(expected) {
        assert!(
            Instant::now() < deadline,
            "{expected} not ready on {endpoint}"
        );
        thread::sleep(Duration::from_millis(30));
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux rootless networking"]
fn busy_port_can_be_retried_and_natural_exit_releases_it() {
    use std::net::TcpListener;
    let mut server = Server::with_demo("port-retry");
    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let endpoint = held.local_addr().unwrap();
    let body = binding(LOOPBACK, "tcp", "127.0.0.1", &endpoint.port().to_string());
    let job = server.create_body(&body);
    let start = format!("{job}/start");
    server.call("POST", &start, 500);
    assert_eq!(
        server.call("GET", &format!("{job}/json"), 200)["State"]["Running"],
        false
    );
    release_port(held);
    server.call("POST", &start, 204);
    assert_eq!(
        server.call("POST", &format!("{job}/wait"), 200)["StatusCode"],
        0
    );
    // Exercise both sides of the race between exec, namespace teardown
    // and relay startup. A fast normal exit must keep its original status.
    for status in [7, 0, 31, 126, 0, 42, 1, 0] {
        let mut quick = body.clone();
        quick["Cmd"] = json!(["sh", "-c", format!("exit {status}")]);
        let id = server.create_body(&quick);
        server.call("POST", &format!("{id}/start"), 204);
        assert_eq!(
            server.call("POST", &format!("{id}/wait"), 200)["StatusCode"],
            status
        );
    }
    let _reclaimed = TcpListener::bind(endpoint).expect("listener survived the job's exit");

    let private = server.create_body(&json!({
        "Image":"demo","Cmd":["true"],"ExposedPorts":{"9000/tcp":{}},
        "HostConfig":{"NetworkMode":"none"}
    }));
    let inspect = server.call("GET", &format!("{private}/json"), 200);
    assert_eq!(inspect["Config"]["ExposedPorts"]["9000/tcp"], json!({}));
    assert!(inspect["NetworkSettings"]["Ports"]["9000/tcp"].is_null());
    server.shutdown();
}

pub(super) fn publish(server: &Server, name: &str, binding: &str) -> SocketAddrV4 {
    docker(
        server,
        &[
            "run",
            "-d",
            "--name",
            name,
            "--network",
            LOOPBACK,
            "--pull",
            "never",
            "-p",
            binding,
            "--expose",
            "9000",
            "demo",
            "sh",
            "-ec",
            HTTP,
            "--",
            name,
        ],
    );
    let published = docker(server, &["port", name, "8080/tcp"]);
    let endpoint: SocketAddrV4 = published.trim().parse().unwrap();
    assert_eq!(endpoint.ip(), &Ipv4Addr::LOCALHOST);
    assert_ne!(endpoint.port(), 0);
    assert_eq!(
        docker(server, &["port", name]),
        format!("8080/tcp -> {endpoint}\n")
    );
    wait_for_response(endpoint, name);
    endpoint
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and Linux rootless networking"]
fn docker_port_reports_live_endpoints_and_stop_allows_reuse() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("docker-port");
    for (mode, mapping) in [
        ("none", "127.0.0.1:0:8080"),
        (LOOPBACK, "127.0.0.1::8080/udp"),
        (LOOPBACK, "0.0.0.0::8080"),
        (LOOPBACK, "8080"),
    ] {
        let mut cmd = docker_command(
            &server,
            &[
                "run",
                "-d",
                "--pull",
                "never",
                "--network",
                mode,
                "-p",
                mapping,
                "demo",
                "true",
            ],
        )
        .unwrap();
        let mut client = tty::Client(
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        assert_eq!(
            client.wait().expect("docker run stalled").code(),
            Some(125),
            "{mode} {mapping}"
        );
    }
    assert_eq!(server.call("GET", "/containers/json?all=1", 200), json!([]));
    let first = publish(&server, "first", "127.0.0.1::8080");
    let display = format!("{first}->8080/tcp");
    let summary = docker(&server, &["ps", "--format", "{{.Ports}}"]);
    assert!(
        summary.contains(&display) && summary.contains("9000/tcp"),
        "{summary}"
    );
    let raw = docker(
        &server,
        &[
            "inspect",
            "--format",
            "{{json .NetworkSettings.Ports}}",
            "first",
        ],
    );
    let ports: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        ports["8080/tcp"],
        json!([{"HostIp":"127.0.0.1","HostPort":first.port().to_string()}])
    );
    assert!(ports["9000/tcp"].is_null());
    let details = server.call("GET", "/containers/first/json", 200);
    assert_eq!(details["HostConfig"]["NetworkMode"], LOOPBACK);
    assert_eq!(
        details["Config"]["ExposedPorts"],
        json!({"8080/tcp":{},"9000/tcp":{}})
    );

    // The second container owns its own 8080 and cannot steal the first's traffic.
    let second = publish(&server, "second", "127.0.0.1:0:8080");
    assert_ne!(first, second);
    wait_for_response(first, "first");
    docker(&server, &["stop", "-t", "0", "first"]);
    assert!(TcpStream::connect(first).is_err());
    wait_for_response(second, "second");

    let fixed = publish(&server, "replacement", &format!("{first}:8080"));
    assert_eq!(fixed, first);
    docker(&server, &["rm", "-f", "replacement"]);
    assert!(TcpStream::connect(fixed).is_err());
    server.shutdown();
    assert!(TcpStream::connect(second).is_err());
}

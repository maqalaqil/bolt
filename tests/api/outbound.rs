//! Containers that do not choose a network reach other machines.
use super::{docker, docker_command, read_reply, Server, TIMEOUT};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, TcpListener, UdpSocket},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

/// An address of this machine that is not loopback. Nothing is sent.
pub(super) fn own_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_loopback() && !address.is_unspecified()).then_some(address)
}

fn serve(listener: TcpListener, body: Vec<u8>) {
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let body = body.clone();
            thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
                let _ = write!(
                    stream,
                    "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            });
        }
    });
}

/// Run a script in a new container and return its exit code and output.
fn run(server: &Server, network: Option<&str>, script: &str) -> (i64, String) {
    let mut host = json!({});
    if let Some(network) = network {
        host["NetworkMode"] = json!(network);
    }
    let path = server.create(&["sh", "-c", script], host);
    server.call("POST", &format!("{path}/start"), 204);
    let mut wait = server.request("POST", &format!("{path}/wait"), "");
    wait.set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut reply = String::new();
    wait.read_to_string(&mut reply).unwrap();
    let code = reply.split("\"StatusCode\":").nth(1).unwrap();
    let code = code.trim_end_matches(['}', '\r', '\n', '0']).to_owned()
        + if code.starts_with('0') { "0" } else { "" };
    let mut logs = server.request("GET", &format!("{path}/logs?stdout=1&stderr=1"), "");
    let mut raw = Vec::new();
    logs.read_to_end(&mut raw).unwrap();
    server.call("DELETE", &path, 204);
    (
        code.parse().unwrap(),
        String::from_utf8_lossy(&raw).into_owned(),
    )
}

#[test]
#[ignore = "requires rootless Linux bridges and BOLT_TEST_ROOTFS"]
fn the_default_bridge_carries_tcp_udp_and_refusals() {
    let Some(address) = own_address() else {
        eprintln!("This host has no address to connect to");
        return;
    };
    let mut server = Server::with_demo("outbound");
    let web = TcpListener::bind((address, 0)).unwrap();
    let port = web.local_addr().unwrap().port();
    let body: Vec<u8> = (0..20_000_000u32).map(|i| (i % 251) as u8).collect();
    let sum = format!("{:x}", Sha256::digest(&body));
    serve(web, body);
    for network in [None, Some("default"), Some("bridge")] {
        let script = format!("wget -T 5 -qO- http://{address}:{port}/ | sha256sum");
        let (code, output) = run(&server, network, &script);
        assert_eq!(code, 0, "{output}");
        assert!(output.contains(&sum), "{output}");
    }

    // A closed port fails at once instead of appearing to connect.
    let closed = TcpListener::bind((address, 0)).unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let script = format!("wget -T 5 -qO- http://{address}:{port}/; echo code $?");
    let (_, output) = run(&server, None, &script);
    assert!(
        output.contains("refused") && output.contains("code 1"),
        "{output}"
    );

    // The host's own loopback stays private, also behind the gateway.
    let local = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = local.local_addr().unwrap().port();
    let gateway = "$(ip route | sed -n 's/^default via \\([^ ]*\\).*/\\1/p')";
    for target in [gateway, "192.0.0.53", "0.0.0.0", "127.0.0.1"] {
        let script = format!("nc -w 1 {target} {port} </dev/null");
        assert_ne!(run(&server, None, &script).0, 0, "{target}");
    }
    local.set_nonblocking(true).unwrap();
    assert!(local.accept().is_err());

    let echo = UdpSocket::bind((address, 0)).unwrap();
    echo.set_read_timeout(Some(TIMEOUT)).unwrap();
    let port = echo.local_addr().unwrap().port();
    let worker = thread::spawn(move || {
        let mut buffer = [0; 100];
        let (size, client) = echo.recv_from(&mut buffer).unwrap();
        let reply = [b"re:", &buffer[..size]].concat();
        echo.send_to(&reply, client).unwrap();
    });
    let script = format!("echo ping | nc -u -w 2 {address} {port}");
    let (_, output) = run(&server, None, &script);
    worker.join().unwrap();
    assert!(output.contains("re:ping"), "{output}");
    server.shutdown();
}

/// The kernel removes a network namespace some time after its last process has
/// ended, on a busy machine seconds later.
#[test]
#[ignore = "requires rootless Linux bridges and BOLT_TEST_ROOTFS"]
fn a_finished_container_cannot_take_traffic_of_the_next_one() {
    let mut server = Server::with_demo("reused-address");
    let path = server.create(&["sleep", "60"], json!({}));
    server.call("POST", &format!("{path}/start"), 204);
    let info = server.call("GET", &format!("{path}/json"), 200);
    let address = info["NetworkSettings"]["Networks"]["bridge"]["IPAddress"].clone();
    let pid = info["State"]["Pid"].to_string();
    // Stay in the container's network after the container has gone.
    let mut lasting = Command::new("nsenter")
        .args(["-t", &pid, "-U", "-n", "--preserve-credentials"])
        .args(["sh", "-c", "echo ready; exec sleep 60"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = [0; 6];
    let output = lasting.stdout.as_mut().unwrap();
    output.read_exact(&mut ready).unwrap();
    let devices = format!("/proc/{}/net/dev", lasting.id());
    let connected = || std::fs::read_to_string(&devices).unwrap().contains("eth0");
    assert!(connected());
    server.call("DELETE", &format!("{path}?force=1"), 204);

    let path = server.create(&["sleep", "60"], json!({}));
    server.call("POST", &format!("{path}/start"), 204);
    let info = server.call("GET", &format!("{path}/json"), 200);
    let next = &info["NetworkSettings"]["Networks"]["bridge"]["IPAddress"];
    let reused = *next == address;
    let shared = connected();
    let _ = lasting.kill();
    let _ = lasting.wait();
    server.call("DELETE", &format!("{path}?force=1"), 204);
    server.shutdown();
    assert!(!reused || !shared, "two interfaces answer for {address}");
}

#[test]
#[ignore = "requires rootless Linux bridges and BOLT_TEST_ROOTFS"]
fn default_bridge_members_share_addresses_but_no_names() {
    let mut server = Server::with_demo("default-bridge");
    let body = json!({"Image":"demo","HostConfig":{},
        "Cmd":["sh","-c","while true; do echo peer | nc -l -p 80; done"]});
    let created = read_reply(
        server.request("POST", "/containers/create?name=web_1", &body.to_string()),
        201,
    );
    let path = format!("/containers/{}", created["Id"].as_str().unwrap());
    server.call("POST", &format!("{path}/start"), 204);
    let info = server.call("GET", &format!("{path}/json"), 200);
    let endpoint = &info["NetworkSettings"]["Networks"]["bridge"];
    assert!(endpoint["Gateway"].as_str().unwrap().ends_with(".1"));
    let address = endpoint["IPAddress"].as_str().unwrap();
    let script = format!(
        "for i in 1 2 3 4 5 6 7 8 9; do nc -w 1 {address} 80 </dev/null && exit; sleep .1; done; exit 1"
    );
    let (code, output) = run(&server, None, &script);
    assert_eq!(code, 0, "{output}");
    assert!(output.contains("peer"), "{output}");
    let network = server.call("GET", "/networks/bridge", 200);
    assert_eq!(network["Containers"].as_object().unwrap().len(), 1);
    // Names are not registered, so a container can still change its own.
    server.call("POST", &format!("{path}/rename?name=web_2"), 204);
    server.call("DELETE", &format!("{path}?force=1"), 204);
    server.call("DELETE", "/networks/bridge", 403);
    let aliased = json!({"Image":"demo","Cmd":["true"],"HostConfig":{"NetworkMode":"bridge"},
        "NetworkingConfig":{"EndpointsConfig":{"bridge":{"Aliases":["web"]}}}});
    read_reply(
        server.request("POST", "/containers/create", &aliased.to_string()),
        400,
    );
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, rootless Linux bridges and BOLT_TEST_ROOTFS"]
fn plain_docker_run_and_created_networks_are_connected() {
    let mut server = Server::with_demo("docker-outbound");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let out = docker(
        &server,
        &["run", "--rm", "--pull=never", "demo", "ip", "route"],
    );
    assert!(out.contains("default via 1"), "{out}");
    docker(&server, &["network", "create", "app"]);
    docker(
        &server,
        &[
            "run",
            "-d",
            "--pull=never",
            "--network",
            "app",
            "--name",
            "db",
            "demo",
            "sleep",
            "60",
        ],
    );
    let script = "ping -c 1 -W 2 db >/dev/null && ip route | grep -q ^default && echo ok";
    let out = docker(
        &server,
        &[
            "run",
            "--rm",
            "--pull=never",
            "--network",
            "app",
            "demo",
            "sh",
            "-c",
            script,
        ],
    );
    assert_eq!(out.trim(), "ok");
    docker(&server, &["rm", "-f", "db"]);
    docker(&server, &["network", "rm", "app"]);
    server.shutdown();
}

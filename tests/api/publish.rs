//! Docker's port options on networks that other machines can reach.
use super::{docker, outbound::own_address, read_reply, Server, TIMEOUT};
use serde_json::{json, Value};
use std::{
    env,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    thread,
    time::{Duration, Instant},
};

/// Answers every connection with the address of its client.
const WHO: &str = r#"while true; do nc -l -p 80 -e sh -c 'netstat -tn | grep ":80 "'; done"#;

fn start(server: &Server, body: &Value) -> String {
    let created = read_reply(
        server.request("POST", "/containers/create", &body.to_string()),
        201,
    );
    let path = format!("/containers/{}", created["Id"].as_str().unwrap());
    server.call("POST", &format!("{path}/start"), 204);
    path
}

fn ports(server: &Server, path: &str, key: &str) -> Vec<SocketAddr> {
    let info = server.call("GET", &format!("{path}/json"), 200);
    let rows = info["NetworkSettings"]["Ports"][key].as_array().unwrap();
    let text = |row: &Value, key: &str| row[key].as_str().unwrap().to_owned();
    rows.iter()
        .map(|row| {
            let ip: IpAddr = text(row, "HostIp").parse().unwrap();
            SocketAddr::new(ip, text(row, "HostPort").parse().unwrap())
        })
        .collect()
}

/// Connect until the service listens, then read everything that it sends.
fn read(address: SocketAddr) -> String {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let mut text = String::new();
        if let Ok(mut stream) = TcpStream::connect(address) {
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let _ = stream.read_to_string(&mut text);
        }
        if !text.is_empty() {
            return text;
        }
        assert!(Instant::now() < deadline, "no service on {address}");
        thread::sleep(Duration::from_millis(30));
    }
}

#[test]
#[ignore = "requires rootless Linux bridges and BOLT_TEST_ROOTFS"]
fn a_port_without_an_address_is_published_everywhere_and_shows_its_clients() {
    let mut server = Server::with_demo("publish-any");
    let path = start(
        &server,
        &json!({"Image":"demo","Cmd":["sh","-c",WHO],
            "HostConfig":{"PortBindings":{"80/tcp":[{"HostPort":""}]}}}),
    );
    let bound = ports(&server, &path, "80/tcp");
    assert_eq!(bound[0].ip(), IpAddr::from(Ipv4Addr::UNSPECIFIED));
    let port = bound[0].port();
    let local = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let info = server.call("GET", &format!("{path}/json"), 200);
    let gateway = &info["NetworkSettings"]["Networks"]["bridge"]["Gateway"];
    let gateway = format!("{}:", gateway.as_str().unwrap());
    // Addresses of this machine's loopback have no route back.
    assert!(read(local).contains(&gateway), "{}", read(local));
    if bound.len() > 1 {
        assert_eq!(bound[1], (Ipv6Addr::UNSPECIFIED, port).into());
        assert!(read((Ipv6Addr::LOCALHOST, port).into()).contains(&gateway));
    }
    if let Some(address) = own_address() {
        let seen = read((address, port).into());
        assert!(seen.contains(&format!("{address}:")), "{seen}");
    }
    // The port is free as soon as the container has stopped.
    server.call("POST", &format!("{path}/stop?t=0"), 204);
    drop(TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).unwrap());
    server.shutdown();
}

#[test]
#[ignore = "requires rootless Linux bridges and BOLT_TEST_ROOTFS"]
fn udp_replies_come_from_the_address_that_the_client_used() {
    let mut server = Server::with_demo("publish-udp");
    for mode in ["bridge", "bolt-loopback"] {
        let path = start(
            &server,
            &json!({"Image":"demo","Cmd":["sh","-c","nc -u -l -p 53 -e cat"],
                "HostConfig":{"NetworkMode":mode,"PortBindings":{"53/udp":[{"HostIp":"0.0.0.0"}]}}}),
        );
        let port = ports(&server, &path, "53/udp")[0].port();
        // One client per service, because nc serves only its first peer. A
        // connected socket accepts replies from this address only.
        let address = match own_address() {
            Some(address) if mode == "bridge" => address,
            _ => Ipv4Addr::new(127, 0, 0, 9).into(),
        };
        let client = UdpSocket::bind((address, 0)).unwrap();
        client.connect((address, port)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let deadline = Instant::now() + TIMEOUT;
        let mut buffer = [0; 2000];
        loop {
            client.send(&[7; 1200]).unwrap();
            if client.recv(&mut buffer).is_ok_and(|size| size == 1200) {
                break;
            }
            assert!(Instant::now() < deadline, "no reply in {mode}");
        }
        server.call("DELETE", &format!("{path}?force=1"), 204);
    }
    server.shutdown();
}

#[test]
#[ignore = "requires rootless Linux bridges and BOLT_TEST_ROOTFS"]
fn a_stopped_service_delivers_its_last_data() {
    let mut server = Server::with_demo("publish-last");
    // The container ends with this reply. Read it slowly and completely.
    let path = start(
        &server,
        &json!({"Image":"demo","Cmd":["sh","-c","head -c 3000000 /dev/zero | nc -l -p 80"],
            "HostConfig":{"PortBindings":{"80/tcp":[{"HostIp":"127.0.0.1"}]}}}),
    );
    let address = ports(&server, &path, "80/tcp")[0];
    let deadline = Instant::now() + TIMEOUT;
    let mut total = 0;
    while total == 0 {
        assert!(Instant::now() < deadline);
        // Until the service listens, its port resets each connection.
        let Ok(mut stream) = TcpStream::connect(address) else {
            thread::sleep(Duration::from_millis(10));
            continue;
        };
        let mut buffer = vec![0; 100_000];
        while let Ok(size @ 1..) = stream.read(&mut buffer) {
            total += size;
            thread::sleep(Duration::from_millis(2));
        }
    }
    assert_eq!(total, 3_000_000);
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and rootless Linux bridges"]
fn docker_publishes_ranges_exposed_ports_and_reports_taken_ones() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("publish-docker");
    let run = |name: &str, options: &[&str]| {
        let mut args = vec!["run", "-d", "--pull", "never", "--name", name];
        args.extend(options);
        args.extend(["demo", "sleep", "60"]);
        docker(&server, &args)
    };
    // Find a free range without keeping it.
    let first = loop {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let free = |p: u16| TcpListener::bind((Ipv4Addr::LOCALHOST, p)).is_ok();
        if port < 65_000 && (port..port + 3).all(free) {
            break port;
        }
    };
    let range = format!("127.0.0.1:{first}-{}", first + 2);
    for (index, name) in ["one", "two", "three"].into_iter().enumerate() {
        run(name, &["-p", &format!("{range}:80")]);
        let port = docker(&server, &["port", name, "80"]);
        assert_eq!(
            port.trim(),
            format!("127.0.0.1:{}", usize::from(first) + index)
        );
    }
    let body = json!({"Image":"demo","Cmd":["true"],
        "HostConfig":{"PortBindings":{"80/tcp":[{"HostIp":"127.0.0.1","HostPort":first.to_string()}]}}});
    let path = server.create_body(&body);
    let failed = server.call("POST", &format!("{path}/start"), 500);
    let message = failed["message"].as_str().unwrap();
    assert!(message.contains("port is already allocated"), "{message}");

    run("all", &["-P", "--expose", "80", "--expose", "53/udp"]);
    let listed = docker(&server, &["port", "all"]);
    assert!(
        listed.contains("80/tcp -> 0.0.0.0:") && listed.contains("53/udp -> 0.0.0.0:"),
        "{listed}"
    );
    let pairs = format!("127.0.0.1:{}-{}:80-81", first, first + 1);
    docker(&server, &["rm", "-f", "one", "two", "three"]);
    run("pairs", &["-p", &pairs]);
    let second = docker(&server, &["port", "pairs", "81/tcp"]);
    assert_eq!(second.trim(), format!("127.0.0.1:{}", first + 1));
    let found = docker(
        &server,
        &["ps", "--format", "{{.Names}}", "--filter", "expose=53/udp"],
    );
    assert_eq!(found.trim(), "all");
    server.shutdown();
}

#[test]
#[ignore = "requires rootless Linux bridges and BOLT_TEST_ROOTFS"]
fn many_clients_share_one_published_port() {
    let mut server = Server::with_demo("publish-many");
    let script = "while true; do nc -l -p 80 -e cat; done";
    let many = format!("for i in 1 2 3 4; do ({script}) & done; wait");
    let path = start(
        &server,
        &json!({"Image":"demo","Cmd":["sh","-c",many],
            "HostConfig":{"PortBindings":{"80/tcp":[{"HostIp":"127.0.0.1"}]}}}),
    );
    let address = ports(&server, &path, "80/tcp")[0];
    let workers: Vec<_> = (0..4u8)
        .map(|seed| {
            thread::spawn(move || {
                let deadline = Instant::now() + TIMEOUT;
                let sent = vec![seed; 200_000];
                for _ in 0..5 {
                    // Retry while every listener is busy with a client.
                    loop {
                        assert!(Instant::now() < deadline, "client {seed} got no echo");
                        let Ok(mut stream) = TcpStream::connect(address) else {
                            continue;
                        };
                        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
                        let mut output = stream.try_clone().unwrap();
                        let data = sent.clone();
                        let writer = thread::spawn(move || {
                            let _ = output.write_all(&data);
                            let _ = output.shutdown(std::net::Shutdown::Write);
                        });
                        let mut back = Vec::new();
                        let _ = stream.read_to_end(&mut back);
                        writer.join().unwrap();
                        if back == sent {
                            break;
                        }
                        assert!(back.len() < sent.len(), "wrong echo for {seed}");
                    }
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
    server.shutdown();
}

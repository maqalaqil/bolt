//! Chosen addresses, names and DNS servers on API networks.
use super::{docker, docker_command, outbound::own_address, Server, TIMEOUT};
use serde_json::{json, Value};
use std::{
    env,
    io::Write,
    net::{Ipv4Addr, TcpListener, UdpSocket},
    thread,
    time::{Duration, Instant},
};

fn available() -> bool {
    env::var_os("BOLT_TEST_DOCKER_CLI").is_some()
}

/// Run a command that has to fail, and return its message.
fn refused(server: &Server, args: &[&str]) -> String {
    let output = docker_command(server, args).unwrap().output().unwrap();
    assert!(!output.status.success(), "{args:?} succeeded");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn run(server: &Server, options: &[&str], script: &str) -> String {
    let mut args = vec!["run", "--rm", "--pull", "never"];
    args.extend(options);
    args.extend(["demo", "sh", "-c", script]);
    docker(server, &args)
}

fn sleep(server: &Server, name: &str, options: &[&str]) {
    let mut args = vec!["run", "-d", "--pull", "never", "--name", name];
    args.extend(options);
    args.extend(["demo", "sleep", "60"]);
    docker(server, &args);
}

fn endpoint(server: &Server, name: &str, network: &str) -> Value {
    let mut info = server.call("GET", &format!("/containers/{name}/json"), 200);
    info["NetworkSettings"]["Networks"][network].take()
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and rootless Linux bridges"]
fn networks_and_containers_get_the_addresses_they_ask_for() {
    if !available() {
        return;
    }
    let mut server = Server::with_demo("addresses");
    let create = ["network", "create", "--internal"];
    let with = |rest: &[&'static str]| [&create[..], rest].concat();
    docker(
        &server,
        &with(&[
            "--subnet",
            "10.77.0.0/16",
            "--ip-range",
            "10.77.5.0/30",
            "--gateway",
            "10.77.0.9",
            "--aux-address",
            "nas=10.77.5.1",
            "team",
        ]),
    );
    let info = server.call("GET", "/networks/team", 200);
    assert_eq!(
        info["IPAM"]["Config"],
        json!([{"Subnet":"10.77.0.0/16","IPRange":"10.77.5.0/30","Gateway":"10.77.0.9",
            "AuxiliaryAddresses":{"nas":"10.77.5.1"}}])
    );
    let overlap = refused(&server, &with(&["--subnet", "10.77.4.0/24", "other"]));
    assert!(overlap.contains("Pool overlaps"), "{overlap}");

    let show = "ip -4 -o addr show eth0; cat /sys/class/net/eth0/address";
    let text = run(&server, &["--network", "team"], show);
    assert!(text.contains(" 10.77.5.0/16 "), "{text}");
    let fixed = ["--network", "team", "--ip", "10.77.9.9"];
    let mac = ["--mac-address", "02:00:00:00:00:09"];
    let text = run(&server, &[&fixed[..], &mac].concat(), show);
    assert!(text.contains(" 10.77.9.9/16 "), "{text}");
    assert!(text.contains("02:00:00:00:00:09"), "{text}");

    // Only a running container holds its fixed address.
    sleep(&server, "first", &fixed);
    let mut second = vec!["create", "--name", "second"];
    second.extend(fixed);
    second.extend(["demo", "sleep", "60"]);
    docker(&server, &second);
    let taken = refused(&server, &["start", "second"]);
    assert!(taken.contains("Address already in use"), "{taken}");
    docker(&server, &["stop", "-t", "0", "first"]);
    docker(&server, &["start", "second"]);
    assert_eq!(
        endpoint(&server, "second", "team")["IPAddress"],
        "10.77.9.9"
    );
    let taken = refused(&server, &["start", "first"]);
    assert!(taken.contains("Address already in use"), "{taken}");

    docker(&server, &with(&["plain"]));
    for (network, ip, message) in [
        ("team", "10.78.0.1", "no configured subnet contains"),
        ("team", "10.77.0.9", "Address already in use"),
        ("plain", "172.18.0.9", "user configured subnets"),
        ("bridge", "172.17.0.9", "user defined networks only"),
    ] {
        let args = [
            "run",
            "--rm",
            "--network",
            network,
            "--ip",
            ip,
            "demo",
            "true",
        ];
        let text = refused(&server, &args);
        assert!(text.contains(message), "{network} {ip}: {text}");
    }
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and rootless Linux bridges"]
fn bridge_options_shape_the_network() {
    if !available() {
        return;
    }
    let mut server = Server::with_demo("bridge-options");
    let option = |key: &str, value: &str| format!("com.docker.network.{key}={value}");
    let apart = option("bridge.enable_icc", "false");
    let mtu = option("driver.mtu", "1400");
    let device = option("container_iface_prefix", "net");
    let listen = option("bridge.host_binding_ipv4", "127.0.0.1");
    docker(
        &server,
        &[
            "network", "create", "-o", &apart, "-o", &mtu, "-o", &device, "-o", &listen, "apart",
        ],
    );
    let serve = "while true; do echo hello | nc -l -p 80; done";
    docker(
        &server,
        &[
            "run",
            "-d",
            "--pull",
            "never",
            "--name",
            "web",
            "--network",
            "apart",
            "-p",
            "80",
            "demo",
            "sh",
            "-c",
            serve,
        ],
    );
    let port = docker(&server, &["port", "web", "80"]);
    let port: std::net::SocketAddr = port.trim().parse().unwrap();
    assert_eq!(port.ip(), Ipv4Addr::LOCALHOST);
    let address = endpoint(&server, "web", "apart")["IPAddress"].take();
    let address = address.as_str().unwrap();
    let script = format!(
        "cat /sys/class/net/net0/mtu; nslookup -type=A web. | grep -c {address}; \
         nc -w 2 {address} 80 </dev/null || echo apart"
    );
    let text = run(&server, &["--network", "apart"], &script);
    assert_eq!(
        text.split_whitespace().collect::<Vec<_>>(),
        ["1400", "1", "apart"]
    );

    let silent = option("bridge.inhibit_ipv4", "true");
    docker(&server, &["network", "create", "-o", &silent, "silent"]);
    let routes = run(&server, &["--network", "silent"], "ip route");
    assert!(!routes.contains("default"), "{routes}");
    for (key, value) in [
        ("bridge.enable_ip_masquerade", "false"),
        ("bridge.gateway_mode_ipv4", "routed"),
        ("bridge.unknown", "1"),
    ] {
        let wrong = option(key, value);
        let text = refused(&server, &["network", "create", "-o", &wrong, "wrong"]);
        assert!(text.contains(key), "{text}");
    }
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and rootless Linux bridges"]
fn linked_containers_get_private_names() {
    if !available() {
        return;
    }
    let mut server = Server::with_demo("links");
    // The final dot keeps the search domains of this machine out of it.
    let lookup = |name: &str| format!("nslookup -type=A {name}. | tail -n +4");
    sleep(&server, "db", &[]);
    let address = endpoint(&server, "db", "bridge")["IPAddress"].take();
    let address = address.as_str().unwrap();
    for name in ["store", "db"] {
        let text = run(&server, &["--link", "db:store"], &lookup(name));
        assert!(text.contains(address), "{name}: {text}");
    }
    // Others do not see the name.
    let text = run(&server, &[], &format!("{} 2>&1; true", lookup("store")));
    assert!(!text.contains(address), "{text}");
    docker(&server, &["stop", "-t", "0", "db"]);
    let args = ["run", "--rm", "--link", "db", "demo", "true"];
    let text = refused(&server, &args);
    assert!(text.contains("non running container"), "{text}");

    docker(&server, &["network", "create", "--internal", "team"]);
    sleep(&server, "cache", &["--network", "team"]);
    let options = ["--network", "team", "--link", "cache:memory"];
    let address = endpoint(&server, "cache", "team")["IPAddress"].take();
    let text = run(&server, &options, &lookup("memory"));
    assert!(text.contains(address.as_str().unwrap()), "{text}");
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and rootless Linux bridges"]
fn added_hosts_and_a_domain_name_appear_in_etc_hosts() {
    if !available() {
        return;
    }
    let mut server = Server::with_demo("hosts");
    let options = [
        "--hostname",
        "web",
        "--domainname",
        "example.test",
        "--add-host",
        "db:192.0.2.9",
        "--add-host",
        "up=host-gateway",
    ];
    let script = "cat /etc/hosts; ip route; cat /proc/sys/kernel/domainname";
    let text = run(&server, &options, script);
    let (_, gateway) = text.split_once("default via ").unwrap();
    let gateway = gateway.split(' ').next().unwrap();
    assert!(text.contains("\tweb.example.test web\n"), "{text}");
    assert!(text.contains("\n192.0.2.9\tdb\n"), "{text}");
    assert!(text.contains(&format!("\n{gateway}\tup\n")), "{text}");
    assert!(text.ends_with("\nexample.test\n"), "{text}");
    // Docker writes the entries of offline containers too.
    let options = ["--network", "none", "--add-host", "db:192.0.2.9"];
    for options in [&options[..], &[&options[..], &["--read-only"]].concat()] {
        let text = run(&server, options, "cat /etc/hosts");
        assert!(text.ends_with("\n192.0.2.9\tdb\n"), "{text}");
    }
    docker(
        &server,
        &[
            "create",
            "--name",
            "kept",
            "--pull",
            "never",
            "--add-host",
            "a:10.1.1.1",
            "demo",
            "true",
        ],
    );
    let info = server.call("GET", "/containers/kept/json", 200);
    assert_eq!(info["HostConfig"]["ExtraHosts"], json!(["a:10.1.1.1"]));
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and rootless Linux bridges"]
fn containers_choose_their_dns_servers() {
    if !available() {
        return;
    }
    let mut server = Server::with_demo("dns");
    let subnet = "10.78.0.0/24";
    docker(&server, &["network", "create", "--subnet", subnet, "team"]);
    let settings = ["--dns-search", "x.test", "--dns-option", "timeout:1"];
    let text = run(&server, &settings, "cat /etc/resolv.conf");
    assert!(text.contains("\nsearch x.test\n"), "{text}");
    assert!(text.contains("timeout:1"), "{text}");
    let text = refused(
        &server,
        &["run", "--rm", "--dns", "127.0.0.1", "demo", "true"],
    );
    assert!(text.contains("cannot reach the DNS server"), "{text}");

    // A member of the network can be the server, even without a way out.
    let answer = r#"dd bs=512 count=1 of=/tmp/q 2>/dev/null
        (head -c 2 /tmp/q; printf '\201\200\0\1\0\1\0\0\0\0'; tail -c +13 /tmp/q
        printf '\300\14\0\1\0\1\0\0\0\74\0\4\300\0\2\7') > /tmp/a
        dd bs=512 if=/tmp/a 2>/dev/null"#;
    let serve = r#"printf '%s' "$1" > /tmp/answer; while true; do nc -u -l -p 53 -w 1 -e sh /tmp/answer; done"#;
    let query = "nslookup -type=A some.name.test | grep -c 192.0.2.7";
    let subnet = "10.79.0.0/24";
    docker(
        &server,
        &[
            "network",
            "create",
            "--internal",
            "--subnet",
            subnet,
            "closed",
        ],
    );
    for (network, ip) in [("team", "10.78.0.53"), ("closed", "10.79.0.53")] {
        docker(
            &server,
            &[
                "run",
                "-d",
                "--pull",
                "never",
                "--network",
                network,
                "--ip",
                ip,
                "demo",
                "sh",
                "-c",
                serve,
                "sh",
                answer,
            ],
        );
        let options = ["--network", network, "--dns", ip];
        let script = format!("for i in 1 2 3 4 5; do {query} && break; sleep 0.2; done");
        let text = run(&server, &options, &script);
        assert_eq!(text.trim().lines().last(), Some("1"), "{network}");
    }

    // Answer every question with 192.0.2.7.
    let Some(address) = own_address() else {
        return server.shutdown();
    };
    let Ok(socket) = UdpSocket::bind((address, 53)) else {
        // Port 53 needs an account that may bind low ports.
        return server.shutdown();
    };
    thread::spawn(move || {
        let mut packet = [0; 512];
        while let Ok((size, client)) = socket.recv_from(&mut packet) {
            let end = 12 + packet[12..size].iter().position(|b| *b == 0).unwrap() + 5;
            let mut reply = packet[..end].to_vec();
            reply[2..12].copy_from_slice(&[0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0]);
            reply.extend([0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 0, 2, 7]);
            let _ = socket.send_to(&reply, client);
        }
    });
    let own = address.to_string();
    for network in ["bridge", "team"] {
        let text = run(&server, &["--network", network, "--dns", &own], query);
        assert_eq!(text.trim(), "1", "{network}");
    }
    server.shutdown();
}

/// A container reaches the host's services, but never those on its loopback.
#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and rootless Linux bridges"]
fn the_host_has_a_name_and_keeps_its_loopback_private() {
    if !available() || own_address().is_none() {
        return;
    }
    let mut server = Server::with_demo("host-name");
    let serve = |address: Ipv4Addr, name: &'static str| {
        let listener = TcpListener::bind((address, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let _ = stream.unwrap().write_all(name.as_bytes());
            }
        });
        port
    };
    let open = serve(Ipv4Addr::UNSPECIFIED, "from the host");
    let private = serve(Ipv4Addr::LOCALHOST, "from the loopback");
    docker(&server, &["network", "create", "team"]);
    for network in ["bridge", "team"] {
        for name in ["host.docker.internal", "gateway.docker.internal"] {
            let script = format!("nc -w 3 {name} {open} </dev/null");
            let text = run(&server, &["--network", network], &script);
            assert_eq!(text, "from the host", "{network} {name}");
        }
        let script = format!("nc -w 3 host.docker.internal {private} </dev/null || echo refused");
        let text = run(&server, &["--network", network], &script);
        assert!(!text.contains("from the loopback"), "{network}: {text}");
    }
    docker(&server, &["network", "create", "--internal", "closed"]);
    let script = "nslookup host.docker.internal >/dev/null 2>&1 || echo unknown";
    let text = run(&server, &["--network", "closed"], script);
    assert_eq!(text.trim(), "unknown");

    // Datagrams return from the address that the container asked.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let port = socket.local_addr().unwrap().port();
    socket
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let script = format!("echo ask | nc -u -w 2 host.docker.internal {port}");
    let client = thread::scope(|scope| {
        let client = scope.spawn(|| run(&server, &[], &script));
        let deadline = Instant::now() + TIMEOUT;
        let mut packet = [0; 16];
        loop {
            if let Ok((_, from)) = socket.recv_from(&mut packet) {
                socket.send_to(b"answer", from).unwrap();
                break;
            }
            assert!(Instant::now() < deadline, "no datagram from the container");
        }
        client.join().unwrap()
    });
    assert_eq!(client, "answer");
    server.shutdown();
}

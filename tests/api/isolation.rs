//! Containers reach neither the host's loopback nor the sockets that the
//! network helper keeps for itself. Every listener on the host sends a random
//! token and records who connected, so a failure names the one that answered.
//! The gateway leads to the host's network address, where the test listens on
//! the same ports. Its token there is the only answer that is allowed.
use super::{
    outbound::{own_address, run},
    read_reply, Server,
};
use serde_json::json;
use std::{
    fs,
    io::Write,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, UdpSocket},
    process::Command,
    sync::{Arc, Mutex},
    thread,
};

/// TCP and UDP services on one port of a host address.
struct Service {
    port: u16,
    token: String,
    visitors: Arc<Mutex<Vec<(&'static str, SocketAddr)>>>,
}

impl Service {
    /// Port 0 selects any free one. None if a program has this port.
    fn listen(address: impl Into<IpAddr>, port: u16) -> Option<Self> {
        let address = address.into();
        let tcp = TcpListener::bind((address, port)).ok()?;
        let port = tcp.local_addr().unwrap().port();
        let udp = UdpSocket::bind((address, port)).ok()?;
        let token = fs::read_to_string("/proc/sys/kernel/random/uuid").unwrap();
        let token = token.trim().to_owned();
        let visitors = Arc::new(Mutex::new(Vec::new()));
        let (seen, reply) = (Arc::clone(&visitors), token.clone());
        thread::spawn(move || {
            while let Ok((mut stream, client)) = tcp.accept() {
                seen.lock().unwrap().push(("tcp", client));
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        let (seen, reply) = (Arc::clone(&visitors), token.clone());
        thread::spawn(move || {
            while let Ok((_, client)) = udp.recv_from(&mut [0; 99]) {
                seen.lock().unwrap().push(("udp", client));
                let _ = udp.send_to(reply.as_bytes(), client);
            }
        });
        Some(Self {
            port,
            token,
            visitors,
        })
    }
}

/// Protocol, state, address and port.
type Socket = (String, String, String, u16);

/// Every socket in the network of process `pid`, if it holds a bridge.
fn sockets(pid: &str) -> Vec<Socket> {
    let script = "cat /proc/thread-self/net/dev; for f in tcp udp tcp6 udp6; do \
        sed \"s/^/$f /\" /proc/thread-self/net/$f; done";
    let output = Command::new("nsenter")
        .args(["-t", pid, "-U", "-n", "--preserve-credentials"])
        .args(["sh", "-c", script])
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    if !text.contains("bolt0:") {
        return Vec::new();
    }
    let row = |line: &str| {
        let words: Vec<_> = line.split_whitespace().collect();
        let (address, port) = words.get(2)?.split_once(':')?;
        let port = u16::from_str_radix(port, 16).ok()?;
        let state = words.get(4)?.to_string();
        Some((words[0].to_owned(), state, address.to_owned(), port))
    };
    text.lines().filter_map(row).collect()
}

/// Sockets of the network helper that wait for a first packet, besides the
/// resolver's, and all of its sockets for a failure message.
fn helper(server: &Server, kinds: [&str; 2]) -> (Vec<Socket>, Vec<Socket>) {
    let parent = server.process.id();
    let mut all = Vec::new();
    for task in fs::read_dir(format!("/proc/{parent}/task")).unwrap() {
        let children = fs::read_to_string(task.unwrap().path().join("children")).unwrap();
        for child in children.split_whitespace() {
            all.extend(sockets(child));
        }
    }
    // Listening TCP and unconnected UDP sockets.
    let waits = |(kind, state, _, port): &&Socket| {
        let idle = if *kind == kinds[0] { "0A" } else { "07" };
        kinds.contains(&kind.as_str()) && state == idle && *port != 53
    };
    let own: Vec<_> = all.iter().filter(waits).cloned().collect();
    for kind in kinds {
        assert!(own.iter().any(|s| s.0 == kind), "no {kind} in {all:?}");
    }
    (own, all)
}

#[test]
#[ignore = "requires rootless Linux bridges, nsenter and BOLT_TEST_ROOTFS"]
fn containers_reach_neither_host_loopback_nor_helper_sockets() {
    let mut server = Server::with_demo("isolation");
    let keeper = server.create(&["sleep", "60"], json!({}));
    server.call("POST", &format!("{keeper}/start"), 204);
    let (own, helper) = helper(&server, ["tcp", "udp"]);
    // Another program can have a port on one of the two addresses.
    let Some(IpAddr::V4(address)) = own_address() else {
        panic!("the host has no network address");
    };
    let pair = |port| {
        let private = Service::listen(Ipv4Addr::LOCALHOST, port)?;
        Some((Service::listen(address, private.port)?, private))
    };
    let mut pairs: Vec<_> = own.iter().filter_map(|(.., port)| pair(*port)).collect();
    pairs.extend((0..20).find_map(|_| pair(0)));
    assert!(pairs.len() > 1, "no port of the helper is free on the host");
    let gateway = "$(ip route | sed -n 's/^default via \\([^ ]*\\).*/\\1/p')";
    for (public, private) in &pairs {
        // On its own loopback a container can only meet itself, where the
        // kernel may connect a closed port to itself. The token decides.
        let (port, token) = (public.port, &public.token);
        let script = format!(
            "for t in {gateway} 10.0.2.1 192.0.0.53 0.0.0.0 127.0.0.1; do \
               if r=$(echo hello | nc -w 2 $t {port}); then \
                 echo \"$t: $r\"; netstat -tn; case $t-$r in \
                   0.*|127.*|*-{token}) ;; *) echo \"ANSWERED tcp $t\";; esac; fi; \
               echo hello | nc -u -w 1 $t {port}; done; netstat -rn"
        );
        let (_, output) = run(&server, None, &script);
        let visits = private.visitors.lock().unwrap().clone();
        let reached = output.contains(&private.token) || !visits.is_empty();
        let found = output.contains(&format!(": {token}"));
        assert!(
            found && !reached && !output.contains("ANSWERED"),
            "port {port}, public {token}, private {}\ncontainer: {output}\n\
             helper: {helper:?}\nvisits to loopback: {visits:?}\nto {address}: {:?}",
            private.token,
            public.visitors.lock().unwrap()
        );
    }
    server.call("DELETE", &format!("{keeper}?force=1"), 204);
    server.shutdown();
}

#[test]
#[ignore = "requires rootless Linux bridges, nsenter and BOLT_TEST_ROOTFS"]
fn ipv6_reaches_neither_host_loopback_nor_helper_sockets() {
    let mut server = Server::with_demo("isolation-6");
    let network = json!({"Name":"six","EnableIPv6":true}).to_string();
    read_reply(server.request("POST", "/networks/create", &network), 201);
    let keeper = server.create(&["sleep", "60"], json!({"NetworkMode":"six"}));
    server.call("POST", &format!("{keeper}/start"), 204);
    let (own, helper) = helper(&server, ["tcp6", "udp6"]);

    let pair = |port| {
        let six = Service::listen(Ipv6Addr::LOCALHOST, port)?;
        Some([Service::listen(Ipv4Addr::LOCALHOST, six.port)?, six])
    };
    let mut pairs: Vec<_> = own.iter().filter_map(|(.., port)| pair(*port)).collect();
    pairs.extend((0..20).find_map(|_| pair(0)));
    assert!(pairs.len() > 1, "no port of the helper is free on the host");
    let gateway = "$(ip -6 route | sed -n 's/^default via \\([^ ]*\\).*/\\1/p')";
    for private in &pairs {
        let port = private[0].port;
        let script = format!(
            "g={gateway}; [ -n \"$g\" ] || echo \"ANSWERED no gateway\"; \
             for t in $g ::ffff:127.0.0.1 64:ff9b::7f00:1 ::1 ::; do \
               if r=$(echo hello | nc -w 2 $t {port}); then \
                 echo \"$t: $r\"; netstat -tna; case $t in \
                   ::1|::|::ffff:*) ;; *) echo \"ANSWERED tcp $t\";; esac; fi; \
               echo hello | nc -u -w 1 $t {port}; done; ip -6 route"
        );
        let (_, output) = run(&server, Some("six"), &script);
        for service in private {
            let visits = service.visitors.lock().unwrap().clone();
            assert!(
                visits.is_empty() && !output.contains(&service.token),
                "port {port}, private {}\ncontainer: {output}\nhelper: {helper:?}\nvisits: {visits:?}",
                service.token
            );
        }
        assert!(!output.contains("ANSWERED"), "{output}\nhelper: {helper:?}");
    }
    server.call("DELETE", &format!("{keeper}?force=1"), 204);
    server.shutdown();
}

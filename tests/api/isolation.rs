//! Containers reach neither the host's loopback nor the sockets that the
//! network helper keeps for itself. Every listener on the host sends a random
//! token and records who connected, so a failure names the one that answered.
//! The gateway leads to the host's network address, where the test listens on
//! the same ports. Its token there is the only answer that is allowed.
use super::{
    outbound::{own_address, run},
    Server,
};
use serde_json::json;
use std::{
    fs,
    io::Write,
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket},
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
    fn listen(address: Ipv4Addr, port: u16) -> Option<Self> {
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

/// Protocol, state and port of each socket in the network of process `pid`.
fn sockets(pid: &str) -> Vec<(String, String, String, u16)> {
    let script = "cat /proc/thread-self/net/dev; for f in tcp udp; do \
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

#[test]
#[ignore = "requires rootless Linux bridges, nsenter and BOLT_TEST_ROOTFS"]
fn containers_reach_neither_host_loopback_nor_helper_sockets() {
    let mut server = Server::with_demo("isolation");
    let keeper = server.create(&["sleep", "60"], json!({}));
    server.call("POST", &format!("{keeper}/start"), 204);
    let parent = server.process.id();
    let mut helper = Vec::new();
    for task in fs::read_dir(format!("/proc/{parent}/task")).unwrap() {
        let children = fs::read_to_string(task.unwrap().path().join("children")).unwrap();
        for child in children.split_whitespace() {
            helper.extend(sockets(child));
        }
    }
    // Listening TCP and unconnected UDP sockets, besides the resolver's.
    let waiting = |(kind, state, _, port): &&(String, String, String, u16)| {
        *port != 53 && state == if kind == "tcp" { "0A" } else { "07" }
    };
    let own: Vec<_> = helper.iter().filter(waiting).collect();
    for kind in ["tcp", "udp"] {
        assert!(own.iter().any(|s| s.0 == kind), "no {kind} in {helper:?}");
    }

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

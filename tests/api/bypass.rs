//! The TCP fast path of `bolt serve --tcp-bypass`. A probe in the container
//! connects to a service on the host's address and then tries to turn the
//! same socket toward services that listen only on the host's loopback.
use super::{outbound::own_address, Server};
use serde_json::json;
use std::{
    env, fs,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener},
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

/// A TCP service that sends a random token and records who connected.
struct Service {
    port: u16,
    token: String,
    visitors: Arc<Mutex<Vec<SocketAddr>>>,
}

impl Service {
    fn listen(address: impl Into<IpAddr>, port: u16) -> Option<Self> {
        let listener = TcpListener::bind((address.into(), port)).ok()?;
        let port = listener.local_addr().unwrap().port();
        let token = fs::read_to_string("/proc/sys/kernel/random/uuid").unwrap();
        let token = token.trim().to_owned();
        let visitors = Arc::new(Mutex::new(Vec::new()));
        let (seen, reply) = (Arc::clone(&visitors), token.clone());
        thread::spawn(move || {
            while let Ok((mut stream, client)) = listener.accept() {
                seen.lock().unwrap().push(client);
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        Some(Self {
            port,
            token,
            visitors,
        })
    }
}

/// The probe, compiled for the container.
fn probe(name: &str) -> PathBuf {
    let folder = env::temp_dir().join(format!("bolt-repoint-{name}-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let target = format!("{}-unknown-linux-musl", env::consts::ARCH);
    let source = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/repoint.rs");
    let build = Command::new("rustc")
        .args(["--edition", "2021", "--target", &target])
        .args(["-C", "linker=rust-lld", "-o"])
        .arg(folder.join("repoint"))
        .arg(source)
        .output()
        .unwrap();
    assert!(build.status.success(), "{build:?}");
    folder
}

/// Start the probe in a container and return its output.
fn connect_and_repoint(bypass: bool) -> (String, Ipv4Addr, [Service; 3]) {
    let Some(IpAddr::V4(host)) = own_address() else {
        panic!("the host has no network address");
    };
    // A public service and a loopback service on the same port, and one more
    // loopback service whose port nothing on the host's address uses.
    let (public, twin) = (0..20)
        .find_map(|_| {
            let public = Service::listen(host, 0)?;
            Some((Service::listen(Ipv4Addr::LOCALHOST, public.port)?, public))
        })
        .map(|(twin, public)| (public, twin))
        .expect("no free port on both addresses");
    let lone = Service::listen(Ipv4Addr::LOCALHOST, 0).unwrap();
    let name = if bypass { "bypass" } else { "relay" };
    let folder = probe(name);
    let folder_text = folder.to_str().unwrap().to_owned();
    let mut options = vec!["--allow-bind-ro", &folder_text];
    if bypass {
        options.push("--tcp-bypass");
    }
    let mut server = Server::with_demo_options(&format!("tcp-{name}"), &options);
    let command = [
        "/probe/repoint".to_owned(),
        host.to_string(),
        public.port.to_string(),
        lone.port.to_string(),
    ];
    let command: Vec<&str> = command.iter().map(String::as_str).collect();
    let mut output = String::new();
    for private in [lone.port, twin.port] {
        let mut args = command.clone();
        let private = private.to_string();
        args[3] = &private;
        let path = server.create(&args, json!({"Binds":[format!("{folder_text}:/probe:ro")]}));
        server.call("POST", &format!("{path}/start"), 204);
        let mut wait = server.request("POST", &format!("{path}/wait"), "");
        wait.set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        let mut reply = String::new();
        if wait.read_to_string(&mut reply).is_err() {
            output += "probe timed out\n";
        }
        let mut logs = server.request("GET", &format!("{path}/logs?stdout=1&stderr=1"), "");
        let mut raw = Vec::new();
        logs.read_to_end(&mut raw).unwrap();
        output += &String::from_utf8_lossy(&raw);
        server.call("DELETE", &format!("{path}?force=1"), 204);
    }
    server.shutdown();
    let _ = fs::remove_dir_all(folder);
    (output, host, [public, twin, lone])
}

fn line<'a>(output: &'a str, label: &str) -> &'a str {
    let found = output
        .lines()
        .find_map(|line| line.split_once(&format!("{label}: ")));
    found.map_or("", |(_, value)| value.trim())
}

#[test]
#[ignore = "requires rootless Linux bridges, rustc for the musl target and BOLT_TEST_ROOTFS"]
fn the_fast_path_reaches_the_host_but_never_its_loopback() {
    let (output, host, [public, twin, lone]) = connect_and_repoint(true);
    let report = || {
        format!(
            "{output}\nvisits: public {:?}, twin {:?}, lone {:?}",
            public.visitors.lock().unwrap(),
            twin.visitors.lock().unwrap(),
            lone.visitors.lock().unwrap()
        )
    };
    assert!(!output.contains("probe timed out"), "{}", report());
    assert_eq!(line(&output, "connect public"), "connected", "{}", report());
    assert!(output.contains(&public.token), "{}", report());
    // The host's own socket took the connection: no relay in between.
    assert_eq!(
        line(&output, "local address"),
        host.to_string(),
        "{}",
        report()
    );
    for label in ["unbind", "bind to lo", "bind after disconnect"] {
        assert_ne!(line(&output, label), "allowed", "{label}: {}", report());
    }
    assert_eq!(
        line(&output, "connect public again"),
        "connected",
        "{}",
        report()
    );
    assert_ne!(
        line(&output, "listen after disconnect"),
        "listening",
        "{}",
        report()
    );
    assert_eq!(line(&output, "own server"), "listening", "{}", report());
    assert_ne!(
        line(&output, "host address, listening port"),
        "connected",
        "{}",
        report()
    );
    assert_eq!(
        line(&output, "connect public without blocking"),
        "connected",
        "{}",
        report()
    );
    assert_eq!(
        line(&output, "local address without blocking"),
        host.to_string(),
        "{}",
        report()
    );
    for private in [&twin, &lone] {
        assert!(private.visitors.lock().unwrap().is_empty(), "{}", report());
        assert!(!output.contains(&private.token), "{}", report());
    }
    assert_ne!(
        line(&output, "host address, loopback-only port"),
        "connected",
        "{}",
        report()
    );
}

#[test]
#[ignore = "requires rootless Linux bridges, rustc for the musl target and BOLT_TEST_ROOTFS"]
fn without_the_option_connections_use_the_relay() {
    let (output, host, [public, twin, lone]) = connect_and_repoint(false);
    assert_eq!(line(&output, "connect public"), "connected", "{output}");
    assert!(output.contains(&public.token), "{output}");
    assert_ne!(line(&output, "local address"), host.to_string(), "{output}");
    for private in [&twin, &lone] {
        assert!(private.visitors.lock().unwrap().is_empty(), "{output}");
        assert!(!output.contains(&private.token), "{output}");
    }
}

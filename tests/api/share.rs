//! Containers on the host's network or on that of another container.
use super::{docker, docker_command, Server};
use std::{
    env, fs,
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

fn run(server: &Server, options: &[&str], script: &str) -> String {
    let mut args = vec!["run", "--rm", "--pull", "never"];
    args.extend(options);
    args.extend(["demo", "sh", "-c", script]);
    docker(server, &args)
}

fn refused(server: &Server, args: &[&str]) -> String {
    let output = docker_command(server, args).unwrap().output().unwrap();
    assert!(!output.status.success(), "{args:?} succeeded");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and Linux 5.12"]
fn a_container_can_use_the_hosts_network() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("host-network");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let _ = stream.unwrap().write_all(b"from the host");
        }
    });
    let script = format!("nc -w 3 127.0.0.1 {port} </dev/null");
    let host = ["--network", "host"];
    assert_eq!(run(&server, &host, &script), "from the host");
    let name = fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
    assert_eq!(run(&server, &host, "hostname"), name);
    assert_eq!(
        run(&server, &host, "cat /etc/resolv.conf"),
        fs::read_to_string("/etc/resolv.conf").unwrap()
    );
    let devices = run(&server, &host, "ls /sys/class/net | sort");
    let mut own: Vec<_> = fs::read_dir("/sys/class/net")
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| !name.starts_with("veth"))
        .collect();
    own.sort();
    assert!(own.iter().all(|name| devices.contains(name)), "{devices}");

    // The host's settings and the account's cgroups stay out of reach.
    let script = "for f in $(find /sys/fs/cgroup -name cgroup.procs 2>/dev/null | head -n 200) \
        /proc/sys/net/ipv4/ip_forward; do (echo 1 > $f) 2>/dev/null && echo wrote $f; done; \
        ip link set lo down 2>/dev/null && echo changed; true";
    assert_eq!(run(&server, &host, script), "");
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok());

    // Other users and exec work there as well.
    let name = [
        "run",
        "-d",
        "--pull",
        "never",
        "--name",
        "web",
        "--network",
        "host",
    ];
    docker(&server, &[&name[..], &["demo", "sleep", "60"]].concat());
    let script = format!("nc -w 3 127.0.0.1 {port} </dev/null");
    let text = docker(&server, &["exec", "web", "sh", "-c", &script]);
    assert_eq!(text, "from the host");
    let info = server.call("GET", "/containers/web/json", 200);
    assert_eq!(info["HostConfig"]["NetworkMode"], "host");
    assert!(info["NetworkSettings"]["Networks"]["host"].is_object());
    docker(&server, &["network", "create", "team"]);
    let text = refused(&server, &["network", "connect", "team", "web"]);
    assert!(text.contains("cannot join others"), "{text}");
    let args = [
        "run",
        "--rm",
        "--network",
        "host",
        "-p",
        "80",
        "demo",
        "true",
    ];
    let output = docker_command(&server, &args).unwrap().output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("discarded"), "{text}");
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and rootless Linux bridges"]
fn containers_can_share_one_network() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("shared-network");
    docker(&server, &["network", "create", "team"]);
    let serve = "while true; do echo hello | nc -l -s 127.0.0.1 -p 80; done";
    for (name, network) in [("app", "team"), ("plain", "bridge"), ("alone", "none")] {
        docker(
            &server,
            &[
                "run",
                "-d",
                "--pull",
                "never",
                "--name",
                name,
                "--network",
                network,
                "demo",
                "sh",
                "-c",
                serve,
            ],
        );
        let shared = format!("container:{name}");
        let options = ["--network", &shared];
        let show = "hostname; cat /etc/resolv.conf; ls /sys/class/net; ip -o addr";
        let own = docker(&server, &["exec", name, "sh", "-c", show]);
        assert_eq!(run(&server, &options, show), own, "{name}");
        let deadline = Instant::now() + Duration::from_secs(10);
        while name != "alone"
            && run(&server, &options, "nc -w 1 127.0.0.1 80 </dev/null; true") != "hello\n"
        {
            assert!(Instant::now() < deadline, "no service in {name}");
        }
        // Only the network is shared.
        let script = "ps | grep -c '[n]c -l'; true";
        assert_eq!(run(&server, &options, script).trim(), "0", "{name}");
    }

    // A port of the first container reaches a service of the second.
    docker(
        &server,
        &[
            "run",
            "-d",
            "--pull",
            "never",
            "--name",
            "front",
            "-p",
            "127.0.0.1::8080",
            "demo",
            "sleep",
            "60",
        ],
    );
    docker(
        &server,
        &[
            "run",
            "-d",
            "--pull",
            "never",
            "--name",
            "side",
            "--network",
            "container:front",
            "demo",
            "sh",
            "-c",
            "while true; do echo side | nc -l -p 8080; done",
        ],
    );
    let address = docker(&server, &["port", "front", "8080"]);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut text = String::new();
    while text != "side\n" {
        assert!(
            Instant::now() < deadline,
            "no answer from the second container"
        );
        text.clear();
        if let Ok(mut stream) = TcpStream::connect(address.trim()) {
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let _ = stream.read_to_string(&mut text);
        }
    }
    let child = docker_command(
        &server,
        &["exec", "side", "ip", "-4", "-o", "addr", "show", "eth0"],
    );
    let output = child.unwrap().stdin(Stdio::null()).output().unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("inet 172."));

    // The network lives on without its owner, but nothing can join it anew.
    docker(&server, &["stop", "-t", "0", "front"]);
    docker(&server, &["exec", "side", "true"]);
    docker(&server, &["stop", "-t", "0", "side"]);
    let text = refused(&server, &["start", "side"]);
    assert!(text.contains("non running container"), "{text}");
    docker(&server, &["start", "front"]);
    docker(&server, &["start", "side"]);

    for (options, message) in [
        (&["-p", "80"][..], "port publishing"),
        (&["--hostname", "x"], "hostname"),
        (&["--dns", "9.9.9.9"], "dns"),
    ] {
        let mut args = vec!["run", "--rm", "--network", "container:front"];
        args.extend(options);
        args.extend(["demo", "true"]);
        let text = refused(&server, &args);
        assert!(text.contains(message), "{text}");
    }
    let args = [
        "run",
        "--rm",
        "--network",
        "container:nobody",
        "demo",
        "true",
    ];
    assert!(refused(&server, &args).contains("No such container"));
    server.shutdown();
}

//! Networks with IPv6 besides IPv4.
use super::{docker, docker_command, Server};
use serde_json::Value;
use std::{env, net::Ipv6Addr};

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
fn containers_reach_each_other_by_ipv6_address_and_name() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("ipv6");
    let create = ["network", "create", "--internal", "--ipv6"];
    let four = ["--subnet", "10.79.0.0/24", "--subnet", "fd00:79::/64"];
    docker(&server, &[&create[..], &four, &["lab"]].concat());
    sleep(&server, "db", &["--network", "lab", "--ip6", "fd00:79::10"]);

    let info = endpoint(&server, "db", "lab");
    assert_eq!(info["GlobalIPv6Address"], "fd00:79::10");
    assert_eq!(info["GlobalIPv6PrefixLen"], 64);
    let network = server.call("GET", "/networks/lab", 200);
    assert_eq!(network["EnableIPv6"], true);
    let member = network["Containers"].as_object().unwrap().values().next();
    assert_eq!(member.unwrap()["IPv6Address"], "fd00:79::10/64");

    let lab = ["--network", "lab"];
    run(&server, &lab, "ping -6 -c 1 -W 3 fd00:79::10");
    run(&server, &lab, "ping -6 -c 1 -W 3 db");
    run(&server, &lab, "ping -4 -c 1 -W 3 db");
    let hosts = run(
        &server,
        &["--network", "lab", "--hostname", "me"],
        "cat /etc/hosts",
    );
    let own = hosts.lines().filter(|line| line.ends_with("\tme"));
    let own: Vec<_> = own.filter_map(|line| line.split('\t').next()).collect();
    assert_eq!(own.len(), 2, "{hosts}");
    assert!(own[1].parse::<Ipv6Addr>().is_ok(), "{hosts}");
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and rootless Linux bridges"]
fn ipv6_is_private_by_default_and_never_reaches_the_hosts_loopback() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("ipv6-private");
    docker(&server, &["network", "create", "--ipv6", "six"]);
    docker(&server, &["network", "create", "four"]);
    sleep(&server, "six-1", &["--network", "six"]);
    sleep(&server, "four-1", &["--network", "four"]);
    let address = endpoint(&server, "six-1", "six")["GlobalIPv6Address"].clone();
    let address: Ipv6Addr = address.as_str().unwrap().parse().unwrap();
    assert_eq!(address.octets()[0], 0xfd);
    assert_eq!(endpoint(&server, "four-1", "four")["GlobalIPv6Address"], "");

    let listener = std::net::TcpListener::bind("[::]:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    for target in ["::ffff:127.0.0.1", "::ffff:7f00:1"] {
        let script = format!(
            "nc -w 2 {target} {port} </dev/null && {{ echo reached; netstat -tna; }} || echo refused"
        );
        let output = run(&server, &["--network", "six"], &script);
        assert!(listener.accept().is_err(), "{target} is the host: {output}");
        assert_eq!(output, "refused\n");
    }
    let args = [
        "run",
        "--rm",
        "--pull",
        "never",
        "--network",
        "six",
        "--ip6",
        "fd00::5",
    ];
    let args = [&args[..], &["demo", "true"]].concat();
    let output = docker_command(&server, &args).unwrap().output().unwrap();
    assert!(
        !output.status.success(),
        "a fixed address needs a chosen subnet"
    );
    server.shutdown();
}

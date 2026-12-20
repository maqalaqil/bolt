//! Containers on several networks, and changes while they run.
use super::{docker, docker_command, read_reply, Server};
use serde_json::{json, Value};
use std::{
    env,
    io::Read,
    net::TcpStream,
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

#[test]
fn docker_java_can_connect_with_a_null_container_config_only() {
    let mut server = Server::start("java-connect");
    let endpoint = "/networks/bridge/connect";
    let connect = |body: Value, status| {
        read_reply(server.request("POST", endpoint, &body.to_string()), status);
    };
    // A well-formed request reaches lookup of the missing container.
    connect(
        json!({"containerConfig":null,"Container":"missing","EndpointConfig":null}),
        404,
    );
    for value in [json!(true), json!({}), json!([]), json!("")] {
        connect(json!({"Container":"missing","containerConfig":value}), 400);
    }
    connect(
        json!({"containerConfig":null,"Container":"missing","unexpected":null}),
        400,
    );
    connect(
        json!({"containerConfig":null,"Container":"missing","EndpointConfig":{"Unknown":true}}),
        400,
    );
    server.shutdown();
}

const SERVE: &str = "while true; do hostname | nc -l -p 80; done";

fn start(server: &Server, name: &str, options: &[&str]) {
    let mut args = vec!["run", "-d", "--pull", "never", "--name", name];
    args.extend(options);
    args.extend(["--hostname", name, "demo", "sh", "-c", SERVE]);
    docker(server, &args);
}

/// The answer of a service, asked from inside a container.
fn ask(server: &Server, from: &str, name: &str) -> Option<String> {
    let script = format!("nc -w 1 {name} 80 </dev/null");
    let mut command = docker_command(server, &["exec", from, "sh", "-c", &script])?;
    let output = command.stdin(Stdio::null()).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

fn expect(server: &Server, from: &str, name: &str, answer: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while ask(server, from, name).as_deref() != Some(answer) {
        assert!(Instant::now() < deadline, "{from} cannot reach {name}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn inspect(server: &Server, name: &str) -> Value {
    server.call("GET", &format!("/containers/{name}/json"), 200)["NetworkSettings"].take()
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and rootless Linux bridges"]
fn a_container_joins_several_networks_and_resolves_names_on_each() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("several");
    docker(&server, &["network", "create", "--internal", "back"]);
    docker(&server, &["network", "create", "front"]);
    start(&server, "db", &["--network", "back"]);
    start(&server, "web", &["--network", "front"]);
    let both = ["--network", "back", "--network", "front"];
    start(&server, "api", &both);
    expect(&server, "api", "db", "db");
    expect(&server, "api", "web", "web");
    expect(&server, "db", "api", "api");
    expect(&server, "web", "api", "api");
    // The networks stay separate for everyone else.
    assert_eq!(ask(&server, "web", "db"), None);
    assert_eq!(ask(&server, "db", "web"), None);

    let networks = &inspect(&server, "api")["Networks"];
    let address = |name: &str| networks[name]["IPAddress"].as_str().unwrap().to_owned();
    assert_ne!(address("back"), address("front"));
    // Reachable subnets never overlap, so members can tell them apart.
    let subnet = |name: &str| {
        let network = server.call("GET", &format!("/networks/{name}"), 200);
        network["IPAM"]["Config"][0]["Subnet"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_ne!(subnet("back"), subnet("front"));
    let path = docker(&server, &["exec", "api", "ip", "route"]);
    let default = path.lines().find(|l| l.starts_with("default")).unwrap();
    assert!(default.contains("eth1"), "{path}");

    // A service that starts later is visible on both sides, then gone.
    start(&server, "late", &["--network", "back"]);
    expect(&server, "api", "late", "late");
    docker(&server, &["rm", "-f", "late"]);
    assert_eq!(ask(&server, "api", "late"), None);
    server.call("DELETE", "/networks/front", 409);
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and rootless Linux bridges"]
fn running_containers_change_networks_without_losing_names_or_ports() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("live");
    docker(&server, &["network", "create", "--internal", "one"]);
    docker(&server, &["network", "create", "two"]);
    start(&server, "peer", &["--network", "two"]);
    let options = ["--network", "one", "-p", "127.0.0.1::80"];
    start(&server, "web", &options);
    let mut host = docker(&server, &["port", "web", "80/tcp"]);
    let published = |host: &str, when: &str| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut text = String::new();
            let result = TcpStream::connect(host.trim()).and_then(|mut stream| {
                stream.set_read_timeout(Some(Duration::from_secs(1)))?;
                stream.read_to_string(&mut text)
            });
            if text.trim() == "web" {
                return;
            }
            assert!(Instant::now() < deadline, "no answer {when}: {result:?}");
            thread::sleep(Duration::from_millis(50));
        }
    };
    published(&host, "before any change");
    assert_eq!(ask(&server, "web", "peer"), None);

    docker(
        &server,
        &["network", "connect", "--alias", "site", "two", "web"],
    );
    expect(&server, "web", "peer", "peer");
    expect(&server, "peer", "web", "web");
    expect(&server, "peer", "site", "web");
    published(&host, "after joining");
    assert_eq!(docker(&server, &["port", "web", "80/tcp"]), host);

    // Leave the first network. The resolver file still works.
    docker(&server, &["network", "disconnect", "one", "web"]);
    expect(&server, "web", "peer", "peer");
    published(&host, "after leaving");
    assert_eq!(
        inspect(&server, "web")["Networks"]
            .as_object()
            .unwrap()
            .len(),
        1
    );

    // Come back, then keep both networks over a restart.
    docker(&server, &["network", "connect", "one", "web"]);
    docker(&server, &["restart", "-t", "0", "web"]);
    expect(&server, "peer", "site", "web");
    expect(&server, "web", "peer", "peer");
    // A restart looks for a free port again, as with Docker.
    host = docker(&server, &["port", "web", "80/tcp"]);
    published(&host, "after a restart");

    for name in ["one", "two"] {
        docker(&server, &["network", "disconnect", name, "web"]);
    }
    assert_eq!(inspect(&server, "web")["Networks"], json!({}));
    assert!(TcpStream::connect(host.trim()).is_err());
    let devices = docker(&server, &["exec", "web", "cat", "/proc/net/dev"]);
    assert!(
        devices.contains("lo:") && !devices.contains("eth"),
        "{devices}"
    );
    docker(&server, &["network", "connect", "bridge", "web"]);
    let path = docker(&server, &["exec", "web", "ip", "route"]);
    assert!(path.contains("default via"), "{path}");
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and rootless Linux bridges"]
fn containers_can_share_an_alias() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("shared-alias");
    docker(&server, &["network", "create", "--internal", "app"]);
    for name in ["web-1", "web-2"] {
        start(
            &server,
            name,
            &["--network", "app", "--network-alias", "web"],
        );
    }
    start(&server, "client", &["--network", "app"]);
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while seen.len() < 2 {
        assert!(Instant::now() < deadline, "only reached {seen:?}");
        if let Some(name) = ask(&server, "client", "web").filter(|n| !seen.contains(n)) {
            seen.push(name);
        }
    }
    docker(&server, &["rm", "-f", "web-1"]);
    expect(&server, "client", "web", "web-2");
    let body = json!({"Container":"client"});
    let reply = |action: &str, status| {
        let path = format!("/networks/app/{action}");
        super::read_reply(server.request("POST", &path, &body.to_string()), status)
    };
    reply("connect", 403);
    reply("disconnect", 200);
    reply("disconnect", 403);
    server.shutdown();
}

/// Compose replaces a container this way, so that the old one keeps running
/// when its successor cannot be created.
#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and rootless Linux bridges"]
fn renamed_containers_answer_to_their_new_name() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("network-rename");
    docker(&server, &["network", "create", "app"]);
    docker(&server, &["network", "create", "--internal", "back"]);
    let options = ["--network", "app", "--network-alias", "web"];
    start(&server, "app-web-1", &options);
    start(&server, "client", &["--network", "app"]);
    docker(&server, &["network", "connect", "back", "client"]);
    let mut create = vec!["create", "--name", "old_app-web-1"];
    create.extend(options);
    create.extend(["--hostname", "new", "demo", "sh", "-c", SERVE]);
    docker(&server, &create);
    docker(&server, &["network", "connect", "back", "old_app-web-1"]);
    expect(&server, "client", "app-web-1", "app-web-1");
    docker(&server, &["rm", "-f", "app-web-1"]);
    docker(&server, &["rename", "old_app-web-1", "app-web-1"]);
    docker(&server, &["start", "app-web-1"]);
    expect(&server, "client", "app-web-1", "new");
    expect(&server, "client", "web", "new");
    assert_eq!(ask(&server, "client", "old_app-web-1"), None);

    // A running container answers to a new name at once, on every network.
    docker(&server, &["rename", "app-web-1", "site"]);
    expect(&server, "client", "site", "new");
    expect(&server, "client", "web", "new");
    assert_eq!(ask(&server, "client", "app-web-1"), None);
    docker(&server, &["network", "disconnect", "app", "client"]);
    expect(&server, "client", "site", "new");
    let names = &inspect(&server, "site")["Networks"]["back"]["Aliases"];
    assert!(
        names.as_array().unwrap().contains(&json!("site")),
        "{names}"
    );
    server.shutdown();
}

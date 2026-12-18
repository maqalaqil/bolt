//! The kernel removes a network namespace some time after its last process
//! has ended, on a busy machine seconds later. These tests hold it open.
use super::{read_reply, Server};
use serde_json::json;
use std::{
    fs,
    io::Read,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

/// A process that stays in a container's network after the container ended.
struct Leftover(Child);

impl Leftover {
    fn of(server: &Server, path: &str) -> Self {
        let info = server.call("GET", &format!("{path}/json"), 200);
        let pid = info["State"]["Pid"].to_string();
        let mut child = Command::new("nsenter")
            .args(["-t", &pid, "-U", "-n", "--preserve-credentials"])
            .args(["sh", "-c", "echo ready; exec sleep 60"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = [0; 6];
        child
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut ready)
            .unwrap();
        // The interface exists as long as this process does.
        let devices = fs::read_to_string(format!("/proc/{}/net/dev", child.id())).unwrap();
        assert!(devices.contains("eth0"));
        Self(child)
    }
}

impl Drop for Leftover {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn address(server: &Server, path: &str) -> String {
    let info = server.call("GET", &format!("{path}/json"), 200);
    let networks = info["NetworkSettings"]["Networks"].as_object().unwrap();
    let endpoint = networks.values().next().unwrap();
    endpoint["IPAddress"].as_str().unwrap().to_owned()
}

fn create_network(server: &Server) {
    let network = json!({"Name":"lab","Internal":true}).to_string();
    read_reply(server.request("POST", "/networks/create", &network), 201);
}

fn create_service(server: &Server) -> String {
    let command = ["nc", "-lk", "-p", "80", "-e", "echo", "alive"];
    server.create(&command, json!({"NetworkMode":"lab"}))
}

/// Start the service and wait until it listens.
fn start(server: &Server, path: &str) {
    server.call("POST", &format!("{path}/start"), 204);
    let info = server.call("GET", &format!("{path}/json"), 200);
    let pid = info["State"]["Pid"].to_string();
    for _ in 0..100 {
        let sockets = Command::new("nsenter")
            .args(["-t", &pid, "-U", "-n", "--preserve-credentials"])
            .args(["sh", "-c", "cat /proc/self/net/tcp /proc/self/net/tcp6"])
            .output()
            .unwrap();
        if String::from_utf8_lossy(&sockets.stdout).contains(":0050 ") {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("the service does not listen");
}

/// Ask once from each of five new containers, which have to look up the
/// address first. A second attempt would hide a wrong answer.
fn ask(server: &Server, address: &str) {
    for attempt in 1..=5 {
        let script = format!("nc -w 2 {address} 80 </dev/null 2>&1");
        let path = server.create(&["sh", "-c", &script], json!({"NetworkMode":"lab"}));
        server.call("POST", &format!("{path}/start"), 204);
        server.call("POST", &format!("{path}/wait"), 200);
        let mut logs = server.request("GET", &format!("{path}/logs?stdout=1&stderr=1"), "");
        let mut output = Vec::new();
        logs.read_to_end(&mut output).unwrap();
        server.call("DELETE", &path, 204);
        let reply = String::from_utf8_lossy(&output);
        assert!(reply.contains("alive"), "attempt {attempt}: {reply}");
    }
}

#[test]
#[ignore = "requires rootless Linux bridges, nsenter and BOLT_TEST_ROOTFS"]
fn a_finished_container_cannot_take_traffic_of_the_next_one() {
    let mut server = Server::with_demo("leftover");
    create_network(&server);
    let service = || create_service(&server);

    // Another container replaces it.
    let first = service();
    start(&server, &first);
    let before = address(&server, &first);
    let oldest = Leftover::of(&server, &first);
    server.call("DELETE", &format!("{first}?force=1"), 204);
    let second = service();
    start(&server, &second);
    assert_eq!(address(&server, &second), before);
    ask(&server, &before);

    // The same container starts again, now with two leftovers.
    let older = Leftover::of(&server, &second);
    server.call("POST", &format!("{second}/kill"), 204);
    server.call("POST", &format!("{second}/wait"), 200);
    start(&server, &second);
    assert_eq!(address(&server, &second), before);
    ask(&server, &before);
    drop((oldest, older));
    server.call("DELETE", &format!("{second}?force=1"), 204);
    server.shutdown();
}

/// Run a script in the private network that holds the bridge.
fn on_bridge(server: &Server, script: &str) -> String {
    let parent = server.process.id();
    for task in fs::read_dir(format!("/proc/{parent}/task")).unwrap() {
        let children = fs::read_to_string(task.unwrap().path().join("children")).unwrap();
        for child in children.split_whitespace() {
            let script = format!("ip link show bolt0 >/dev/null 2>&1 || exit 9; {script}");
            let output = Command::new("nsenter")
                .args(["-t", child, "-U", "-n", "--preserve-credentials"])
                .args(["sh", "-c", &script])
                .output()
                .unwrap();
            if output.status.code() != Some(9) {
                assert!(output.status.success(), "{script}: {output:?}");
                return String::from_utf8(output.stdout).unwrap();
            }
        }
    }
    panic!("no bridge");
}

/// A start that was killed can leave the old interface switched off under its
/// name, or an interface of the new container that nothing uses.
#[test]
#[ignore = "requires rootless Linux bridges, iproute2, nsenter and BOLT_TEST_ROOTFS"]
fn an_interrupted_start_does_not_block_the_next_one() {
    let mut server = Server::with_demo("interrupted");
    create_network(&server);
    let first = create_service(&server);
    start(&server, &first);
    let before = address(&server, &first);
    let leftover = Leftover::of(&server, &first);
    server.call("DELETE", &format!("{first}?force=1"), 204);
    let number = u32::from(before.parse::<std::net::Ipv4Addr>().unwrap());
    on_bridge(&server, &format!("ip link set veth{number:08x} down"));

    let second = create_service(&server);
    start(&server, &second);
    assert_eq!(address(&server, &second), before);
    ask(&server, &before);
    let unused = Leftover::of(&server, &second);
    server.call("DELETE", &format!("{second}?force=1"), 204);

    let third = create_service(&server);
    start(&server, &third);
    assert_eq!(address(&server, &third), before);
    ask(&server, &before);
    // Only the newest interface of this address is on, and has its MAC.
    let name = format!(": veth{number:08x}");
    let links = on_bridge(&server, "ip -o link show master bolt0");
    let own = links.lines().filter(|l| l.contains(&name));
    let (on, off): (Vec<&str>, Vec<&str>) = own.partition(|l| l.contains("state UP"));
    assert_eq!((on.len(), off.len()), (1, 2), "{links}");
    assert!(off.iter().all(|l| l.contains("state DOWN")), "{links}");
    let table = on_bridge(&server, "bridge fdb show br bolt0");
    // Docker's scheme: 02:42 and the four bytes of the address.
    let [a, b, c, d] = number.to_be_bytes();
    let mac = format!("02:42:{a:02x}:{b:02x}:{c:02x}:{d:02x} ");
    let current = on[0].split(": ").nth(1).unwrap();
    let current = format!("dev {} ", current.split('@').next().unwrap());
    let mut learned = table.lines().filter(|l| l.starts_with(&mac)).peekable();
    assert!(learned.peek().is_some(), "{table}");
    assert!(learned.all(|l| l.contains(&current)), "{table}");
    // Nothing stays once the old namespaces are gone.
    drop((leftover, unused));
    let gone = (0..100).any(|_| {
        thread::sleep(Duration::from_millis(50));
        on_bridge(&server, "ip -o link show").matches(&name).count() == 1
    });
    assert!(gone, "old interfaces stay");
    ask(&server, &before);
    server.call("DELETE", &format!("{third}?force=1"), 204);
    server.shutdown();
}

/// Containers that start at the same moment get one address each.
#[test]
#[ignore = "requires rootless Linux bridges, nsenter and BOLT_TEST_ROOTFS"]
fn containers_can_start_at_the_same_time_after_others_ended() {
    let mut server = Server::with_demo("together");
    create_network(&server);
    for _ in 0..3 {
        let services: Vec<_> = (0..4).map(|_| create_service(&server)).collect();
        thread::scope(|scope| {
            for path in &services {
                scope.spawn(|| start(&server, path));
            }
        });
        let mut addresses: Vec<_> = services.iter().map(|p| address(&server, p)).collect();
        addresses.iter().for_each(|a| ask(&server, a));
        addresses.sort();
        addresses.dedup();
        assert_eq!(addresses.len(), 4);
        for path in &services {
            server.call("DELETE", &format!("{path}?force=1"), 204);
        }
    }
    server.shutdown();
}

/// More old namespaces than an address has interface names.
#[test]
#[ignore = "requires rootless Linux bridges, nsenter and BOLT_TEST_ROOTFS"]
fn many_old_interfaces_do_not_stop_a_restart() {
    let mut server = Server::with_demo("many-leftovers");
    create_network(&server);
    let service = create_service(&server);
    start(&server, &service);
    let before = address(&server, &service);
    let mut old = Vec::new();
    for _ in 0..18 {
        old.push(Leftover::of(&server, &service));
        server.call("POST", &format!("{service}/kill"), 204);
        server.call("POST", &format!("{service}/wait"), 200);
        start(&server, &service);
    }
    assert_eq!(address(&server, &service), before);
    ask(&server, &before);
    drop(old);
    server.call("DELETE", &format!("{service}?force=1"), 204);
    server.shutdown();
}

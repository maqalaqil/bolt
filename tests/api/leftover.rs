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

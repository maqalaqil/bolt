//! Built-in discovery and private project networking on Bolt's API socket.
use super::{docker, docker_command, read_reply, Server};
use serde_json::{json, Value};

#[test]
fn network_discovery_is_bounded_and_never_exposes_host_networks() {
    let mut server = Server::start("networks");
    let rows = server.call("GET", "/v1.44/networks", 200);
    assert_eq!(rows.as_array().unwrap().len(), 4);
    let bridge = server.call("GET", "/networks/bridge", 200);
    assert_eq!(bridge, rows[0]);
    assert_eq!(
        (&bridge["Name"], &bridge["Driver"]),
        (&json!("bridge"), &json!("bridge"))
    );
    assert_eq!(bridge["Internal"], false);
    assert_eq!(rows[1]["Driver"], "host");
    assert_eq!(rows[1]["Internal"], false);
    assert_eq!(server.call("GET", "/networks/host", 200), rows[1]);
    let rows = json!([rows[2], rows[3]]);
    assert_eq!(rows[0]["Name"], "none");
    assert_eq!(rows[0]["Driver"], "null");
    assert_eq!(rows[1]["Name"], "bolt-loopback");
    assert_ne!(rows[0]["Id"], rows[1]["Id"]);
    let id = rows[1]["Id"].as_str().unwrap();
    assert_eq!(id.len(), 64);
    for key in ["bolt-loopback", id, &id[..12]] {
        let target = format!("/networks/{key}?scope=local&verbose=true");
        let inspected = server.call("GET", &target, 200);
        assert_eq!(inspected, rows[1]);
        assert_eq!(inspected["Containers"], json!({}));
        assert_eq!(inspected["Internal"], true);
    }

    let list = |f: Value| server.call("GET", &format!("/networks?filters={f}"), 200);
    for filter in [
        json!({"driver":["bolt-loopback"],"scope":["local"]}),
        json!({"name":{"^bolt":true},"type":["builtin"]}),
        json!({"name":["unknown","back$"]}),
        json!({"name":["loop"]}),
        json!({"id":[&id[..12]]}),
    ] {
        assert_eq!(list(filter), json!([rows[1]]));
    }
    for filter in [
        json!({"type":["custom"]}),
        json!({"scope":["swarm"]}),
        json!({"name":{"example_default":true}}),
        json!({"name":["^loopback$"]}),
        json!({"driver":["null"],"name":["loop"]}),
        json!({"label":{"com.docker.compose.project=example":true}}),
    ] {
        assert_eq!(list(filter), json!([]));
    }
    for path in [
        "/networks?filters=[]",
        "/networks?filters=%XX",
        "/networks?filters={}&filters={}",
        "/networks?other=true",
        "/networks/none?verbose=bad",
        "/networks/none?scope=local&scope=local",
        "/networks/none/extra",
    ] {
        server.call("GET", path, 400);
    }
    for filter in [
        json!({"name":[".*"]}),
        json!({"name":[]}),
        json!({"type":["anything"]}),
        json!({"label":{"disabled":false}}),
        json!({"driver":[""]}),
        json!({"id":["not-hex"]}),
        json!({"unexpected":["host"]}),
    ] {
        server.call("GET", &format!("/networks?filters={filter}"), 400);
    }
    read_reply(server.request("GET", "/networks", "{}"), 400);
    server.call("GET", "/networks/lab_default", 404);
    server.call("GET", "/networks/none?scope=swarm", 404);
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, Linux namespaces and BOLT_TEST_ROOTFS"]
fn docker_networks_track_live_jobs_across_rename_and_exit() {
    let mut server = Server::with_demo("network-cli");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let names = docker(
        &server,
        &[
            "network",
            "list",
            "--format",
            "{{.Name}}",
            "--filter",
            "type=builtin",
        ],
    );
    let mut names = names.lines().collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(names, ["bolt-loopback", "bridge", "host", "none"]);
    assert!(docker(
        &server,
        &[
            "network",
            "ls",
            "-q",
            "--filter",
            "label=com.docker.compose.project=example",
        ],
    )
    .is_empty());
    let short = docker(
        &server,
        &["network", "ls", "-q", "--filter", "name=loopback"],
    );
    let key = short.trim();
    assert_eq!(key.len(), 12);
    let inspect = || {
        let text = docker(&server, &["network", "inspect", "--verbose", key]);
        serde_json::from_str::<Value>(&text).unwrap()[0].clone()
    };
    let path = server.create(&["sleep", "60"], json!({"NetworkMode":"bolt-loopback"}));
    let id = path.strip_prefix("/containers/").unwrap();
    assert_eq!(inspect()["Containers"], json!({}));
    server.call("POST", &format!("{path}/start"), 204);
    let offline = server.launch(&["sleep", "60"]);
    let net = inspect();
    assert_eq!(net["Name"], "bolt-loopback");
    let members = &net["Containers"];
    assert_eq!(members.as_object().unwrap().len(), 1);
    assert_eq!(members[id]["Name"], format!("bolt-{}", &id[..12]));
    assert_eq!(members[id]["IPv4Address"], "");
    let by_name = docker(&server, &["network", "inspect", "bolt-loopback"]);
    assert_eq!(serde_json::from_str::<Value>(&by_name).unwrap()[0], net);
    for filter in [key, "bolt-loopback"] {
        let cid = docker(
            &server,
            &[
                "ps",
                "-q",
                "--no-trunc",
                "--filter",
                &format!("network={filter}"),
            ],
        );
        assert_eq!(cid.trim(), id);
    }
    let container = server.call("GET", &format!("{path}/json"), 200);
    let endpoint = &container["NetworkSettings"]["Networks"]["bolt-loopback"];
    assert_eq!(endpoint["NetworkID"], net["Id"]);
    assert_eq!(endpoint["EndpointID"], members[id]["EndpointID"]);
    assert_eq!(endpoint["EndpointID"].as_str().unwrap().len(), 64);
    docker(&server, &["rename", id, "renamed"]);
    assert_eq!(inspect()["Containers"][id]["Name"], "renamed");
    docker(&server, &["kill", id]);
    server.call("POST", &format!("{path}/wait"), 200);
    assert_eq!(inspect()["Containers"], json!({}));
    let exited = server.call("GET", &format!("{path}/json"), 200);
    assert_eq!(
        exited["NetworkSettings"]["Networks"]["bolt-loopback"]["EndpointID"],
        ""
    );
    server.call("POST", &format!("{path}/start"), 204);
    assert_eq!(inspect()["Containers"][id]["Name"], "renamed");
    server.call("POST", &format!("{path}/kill"), 204);
    server.call("POST", &format!("{path}/wait"), 200);
    assert_eq!(inspect()["Containers"], json!({}));
    let none = server.call("GET", "/networks/none", 200);
    assert!(none["Containers"]
        .get(offline.strip_prefix("/containers/").unwrap())
        .is_some());
    server.shutdown();
}

#[test]
fn unsupported_bridges_and_endpoint_overrides_fail_before_launch() {
    let mut server = Server::start("net-policy");
    for request in [
        "{}",
        r#"{"Name":"public","Internal":false,"Internal":true}"#,
        r#"{"Name":"public","Internal":true,"Labels":{"a":"1","a":"2"}}"#,
    ] {
        read_reply(server.request("POST", "/networks/create", request), 400);
    }
    for option in [
        json!({"Driver":"overlay"}),
        json!({"EnableIPv6":true}),
        json!({"EnableIPv4":false}),
        json!({"Name":"none"}),
        json!({"Name":"bridge"}),
        json!({"Name":"host"}),
        json!({"Options":{"mtu":"1400"}}),
        json!({"IPAM":{"Config":[{"Subnet":"10.1.0.0/8"}]}}),
        json!({"IPAM":{"Driver":"dhcp"}}),
        json!({"ConfigOnly":true}),
        json!({"Scope":"swarm"}),
        json!({"Ingress":true}),
        json!({"Labels":{"bad=key":"test"}}),
        json!({"Unknown":null}),
    ] {
        let mut req = json!({"Name":"team","Internal":true});
        req.as_object_mut()
            .unwrap()
            .extend(option.as_object().unwrap().clone());
        read_reply(
            server.request("POST", "/networks/create", &req.to_string()),
            400,
        );
    }
    let body = |ep: Value| {
        json!({"Image":"demo","Cmd":["true"],
        "HostConfig":{"NetworkMode":"team"},"NetworkingConfig":{"EndpointsConfig":ep}})
    };
    for ep in [
        json!({"none":{}}),
        json!({"team":{},"host":{}}),
        json!({"team":{},"bad/name":{}}),
        json!({"team":{"IPAddress":"10.0.2.32"}}),
        json!({"team":{"NetworkID":"another"}}),
        json!({"team":{"Gateway":"10.0.2.2"}}),
        json!({"team":{"GwPriority":"high"}}),
        json!({"team":{"MacAddress":"01:00:5e:00:00:01"}}),
        json!({"team":{"DriverOpts":{"com.docker.network.endpoint.sysctls":"x"}}}),
        json!({"team":{"Aliases":[42]}}),
        json!({"team":{"Links":["bad/name:y"]}}),
        json!({"team":{"IPAMConfig":{"IPv4Address":"10.0.2"}}}),
        json!({"team":{"IPAMConfig":{"IPv6Address":"fd00::2"}}}),
    ] {
        read_reply(
            server.request("POST", "/containers/create", &body(ep).to_string()),
            400,
        );
    }
    for mode in ["host", "container:other", "none", "bolt-loopback"] {
        let mut conflicting = body(json!({"team":{}}));
        conflicting["HostConfig"]["NetworkMode"] = json!(mode);
        read_reply(
            server.request("POST", "/containers/create", &conflicting.to_string()),
            400,
        );
    }
    server.call("DELETE", "/networks/none", 403);
    server.call("DELETE", "/networks/bridge", 403);
    server.call("DELETE", "/networks/team", 404);
    assert_eq!(
        server
            .call("GET", "/networks", 200)
            .as_array()
            .unwrap()
            .len(),
        4
    );
    server.shutdown();
}

fn network_id_of(server: &Server, name: &str) -> String {
    let info = server.call("GET", &format!("/networks/{name}"), 200);
    info["Id"].as_str().unwrap().to_owned()
}

#[test]
#[ignore = "requires Docker CLI, rootless Linux bridges and BOLT_TEST_ROOTFS"]
fn docker_internal_bridges_isolate_reused_names_and_addresses() {
    let mut server = Server::with_demo("net-private");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let web = r#"while true; do printf 'HTTP/1.0 200 OK\r\n\r\n%s\n' "$1" | nc -l -p 8080 >/dev/null; done"#;
    let client = |net: &str, script: &str| {
        docker(
            &server,
            &[
                "run",
                "--rm",
                "--read-only",
                "--pull=never",
                "--network",
                net,
                "demo",
                "sh",
                "-ec",
                script,
            ],
        )
    };
    let bridge = network_id_of(&server, "bridge");
    let body = json!({"Image":"demo","Cmd":["true"],"HostConfig":{"NetworkMode":"bridge"},
        "NetworkingConfig":{"EndpointsConfig":{"bridge":{"NetworkID":bridge}}}});
    let created = server.request("POST", "/containers/create", &body.to_string());
    let created = read_reply(created, 201)["Id"].as_str().unwrap().to_owned();
    server.call("DELETE", &format!("/containers/{created}"), 204);
    for net in ["red", "blue"] {
        let result = docker(
            &server,
            &[
                "network",
                "create",
                "--internal",
                "--driver",
                "bridge",
                "--label",
                "team=demo",
                net,
            ],
        );
        let id = result.trim();
        assert_eq!(id.len(), 64);
        let path = format!("/networks/{}", &id[..12]);
        let info = server.call("GET", &path, 200);
        assert_eq!(info["Name"], net);
        assert_eq!(info["Internal"], true);
        assert_eq!(info["Labels"]["team"], "demo");
        // Testcontainers for Go repeats the network's ID in the endpoint.
        let endpoint = |id: &str| {
            json!({"Image":"demo","Cmd":["true"],"HostConfig":{"NetworkMode":net},
                "NetworkingConfig":{"EndpointsConfig":{net:{"NetworkID":id}}}})
            .to_string()
        };
        let created = server.request("POST", "/containers/create", &endpoint(id));
        let created = read_reply(created, 201)["Id"].as_str().unwrap().to_owned();
        server.call("DELETE", &format!("/containers/{created}"), 204);
        let other = network_id_of(&server, "bridge");
        read_reply(
            server.request("POST", "/containers/create", &endpoint(&other)),
            400,
        );
        let name = format!("{net}-server");
        let job = docker(
            &server,
            &[
                "run",
                "-d",
                "--read-only",
                "--name",
                &name,
                "--network",
                net,
                "--network-alias",
                "web",
                "--pull=never",
                "demo",
                "sh",
                "-ec",
                web,
                "web",
                net,
            ],
        );
        let job = job.trim();
        let record = server.call("GET", &path, 200);
        let address = record["Containers"][job]["IPv4Address"].as_str().unwrap();
        let (address, prefix) = address.split_once('/').unwrap();
        let subnet = record["IPAM"]["Config"][0]["Subnet"].as_str().unwrap();
        assert!(subnet.ends_with(&format!("/{prefix}")), "{subnet}");
        let container = server.call("GET", &format!("/containers/{job}/json"), 200);
        assert_eq!(
            container["NetworkSettings"]["Networks"][net]["NetworkID"],
            id
        );
        assert_eq!(
            container["NetworkSettings"]["Networks"][net]["IPAddress"],
            address
        );
        server.call("DELETE", &path, 409);
    }
    let names = docker(
        &server,
        &[
            "network",
            "ls",
            "--filter",
            "type=custom",
            "--filter",
            "label=team=demo",
            "--format",
            "{{.Name}}",
        ],
    );
    let mut names = names.lines().collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(names, ["blue", "red"]);
    for (net, other) in [("red", "blue"), ("blue", "red")] {
        let script = format!(
            r#"
            if ip route show | grep -q '^default'; then exit 1; fi
            grep -q '^nameserver 192.0.0.53' /etc/resolv.conf
            nslookup -type=A {other}-server 2>&1 | grep -q NXDOMAIN
            nslookup -type=A {net}-server | grep -q '^Address: 1[79]'
            wget -T 2 -qO - http://web:8080/
        "#
        );
        assert_eq!(client(net, &script).trim(), net);
    }
    for net in ["red", "blue"] {
        let name = format!("{net}-server");
        docker(&server, &["kill", &name]);
        docker(&server, &["wait", &name]);
        server.call("DELETE", &format!("/networks/{net}"), 409);
        client(net, "nslookup -type=A web 2>&1 | grep -q NXDOMAIN");
        docker(&server, &["rm", &name]);
        docker(&server, &["network", "rm", net]);
        server.call("GET", &format!("/networks/{net}"), 404);
    }
    server.shutdown();
}

#[test]
#[ignore = "requires rootless Linux bridges and BOLT_TEST_ROOTFS"]
fn internal_bridge_dns_reservations_follow_container_lifecycle() {
    let mut server = Server::with_demo("net-api");
    let definition = r#"{"Name":"project","Internal":true,"Labels":{"project":"test"}}"#;
    let create = |status| {
        read_reply(
            server.request("POST", "/networks/create", definition),
            status,
        )
    };
    let network = create(201);
    create(409);
    let id = network["Id"].as_str().unwrap();
    let job = |alias: &str, status| {
        let body = json!({
            "Image":"demo","Cmd":["sleep","60"],"HostConfig":{"NetworkMode":"project","ReadonlyRootfs":true},
            "NetworkingConfig":{"EndpointsConfig":{"project":{"Aliases":[alias]}}}
        });
        let response = read_reply(
            server.request("POST", "/containers/create", &body.to_string()),
            status,
        );
        format!(
            "/containers/{}",
            response["Id"].as_str().unwrap_or_default()
        )
    };
    let check = |query: &str| {
        let path = server.create(
            &["sh", "-ec", query],
            json!({"NetworkMode":"project","ReadonlyRootfs":true}),
        );
        server.call("POST", &format!("{path}/start"), 204);
        assert_eq!(
            server.call("POST", &format!("{path}/wait"), 200)["StatusCode"],
            0,
            "{query}"
        );
        server.call("DELETE", &path, 204);
    };
    let web = job("web", 201);
    // Containers can share an alias. The second one never starts here.
    let spare = job("WEB", 201);
    job("foo.localhost", 400);
    server.call("DELETE", "/networks/project", 409);
    check("nslookup -type=A web 2>&1 | grep -q NXDOMAIN");
    for _ in 0..2 {
        server.call("POST", &format!("{web}/start"), 204);
        check("nslookup -type=A WEB | grep -q '^Address: 1[79]'");
        server.call("POST", &format!("{web}/kill"), 204);
        server.call("POST", &format!("{web}/wait"), 200);
        check("nslookup -type=A web 2>&1 | grep -q NXDOMAIN");
    }
    server.call("DELETE", &spare, 204);
    server.call("DELETE", &web, 204);
    let replacement = job("web", 201);
    server.call("DELETE", &replacement, 204);
    server.call("DELETE", &format!("/networks/{id}"), 204);
    assert_ne!(create(201)["Id"], id);
    server.call("DELETE", &format!("/networks/{id}"), 404);
    server.call("DELETE", "/networks/project", 204);
    server.shutdown();
}

#[test]
#[ignore = "requires rootless Linux bridges, pidfds and BOLT_TEST_ROOTFS"]
fn loss_of_bridge_helper_stops_only_its_own_members() {
    use std::{
        fs,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
    };
    let mut server = Server::with_demo("bridge-loss");
    let parent = server.process.id();
    let children = || {
        fs::read_to_string(format!("/proc/{parent}/task/{parent}/children"))
            .unwrap()
            .split_whitespace()
            .map(|n| n.parse::<i32>().unwrap())
            .filter(|n| {
                // Another child writes the records.
                let command = fs::read(format!("/proc/{n}/cmdline")).unwrap();
                !command.ends_with(b"__records\0")
            })
            .collect::<Vec<_>>()
    };
    let create = |name: &str| {
        read_reply(
            server.request(
                "POST",
                "/networks/create",
                &json!({"Name":name,"Internal":true}).to_string(),
            ),
            201,
        );
    };
    create("first");
    // Before launching jobs there is exactly one direct helper. Pin its
    // identity and recheck parentage before signalling it through its pidfd.
    let [helper]: [i32; 1] = children().try_into().unwrap();
    // SAFETY: pidfd_open creates a new descriptor, owned below on success.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, helper, 0u32) } as i32;
    assert!(fd >= 0);
    let owner = unsafe { OwnedFd::from_raw_fd(fd) };
    assert_eq!(children(), [helper]);
    create("second");
    let run = |name: &str| {
        let path = server.create(
            &["sh", "-ec", "echo ready; exec sleep 60"],
            json!({"NetworkMode":name,"ReadonlyRootfs":true}),
        );
        server.call("POST", &format!("{path}/start"), 204);
        // Exercise loss during execution, independently of startup timing.
        let mut logs = server.follow(&path, "stdout=1");
        assert_eq!(super::demux(&super::read_chunk(&mut logs))[0], b"ready\n");
        path
    };
    let members = [run("first"), run("first")];
    let other = run("second");
    // SAFETY: only the pinned helper belonging to this test can be targeted.
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            owner.as_raw_fd(),
            libc::SIGKILL,
            std::ptr::null::<libc::siginfo_t>(),
            0u32,
        )
    };
    assert_eq!(result, 0);
    for member in members {
        assert_eq!(
            server.call("POST", &format!("{member}/wait"), 200)["StatusCode"],
            137
        );
        server.call("POST", &format!("{member}/start"), 500);
        server.call("DELETE", &member, 204);
    }
    assert!(!children().contains(&helper));
    server.call("DELETE", "/networks/first", 204);
    assert_eq!(
        server.call("GET", &format!("{other}/json"), 200)["State"]["Running"],
        true
    );
    server.call("DELETE", &format!("{other}?force=1"), 204);
    server.call("DELETE", "/networks/second", 204);
    assert!(children().is_empty());
    server.shutdown();
}

#[test]
#[ignore = "requires rootless Linux bridges and BOLT_TEST_ROOTFS"]
fn prune_removes_only_unused_matching_networks_and_waits_for_the_store() {
    let mut server = Server::with_demo("prune-labeled-networks");
    for name in ["keep", "one", "two", "attached", "other"] {
        let mut labels = json!({"session":"test"});
        if name == "other" {
            labels = json!({"session":"other"});
        }
        if name == "keep" {
            labels["keep"] = json!("true");
        }
        let body = json!({"Name":name, "Internal":true, "Labels":labels});
        read_reply(
            server.request("POST", "/networks/create", &body.to_string()),
            201,
        );
    }
    server.create(&["true"], json!({"NetworkMode":"attached"}));
    for invalid in [
        "[]",
        r#"{"label":[]}"#,
        r#"{"label":{"session=test":false}}"#,
        r#"{"until":["1"]}"#,
        r#"{"dangling":["true"]}"#,
    ] {
        server.call("POST", &format!("/networks/prune?filters={invalid}"), 400);
    }
    read_reply(
        server.request(
            "POST",
            "/networks/prune",
            r#"{"filters":{"label":["session=test"]}}"#,
        ),
        400,
    );
    let filters = json!({"label":{"session=test":true},"label!":["keep"]});
    let path = format!("/networks/prune?filters={filters}");
    assert_eq!(
        server.call("POST", &path, 200),
        json!({"NetworksDeleted":["one","two"]})
    );
    assert_eq!(
        server.call("POST", &path, 200),
        json!({"NetworksDeleted":[]})
    );
    server.replace(false, &[]);
    for name in ["one", "two"] {
        server.call("GET", &format!("/networks/{name}"), 404);
    }
    for name in [
        "keep",
        "other",
        "attached",
        "bridge",
        "none",
        "host",
        "bolt-loopback",
    ] {
        server.call("GET", &format!("/networks/{name}"), 200);
    }
}

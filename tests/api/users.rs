//! Docker CLI migration must preserve the selected identity on every launch.
use super::{docker, docker_command, read_reply, Server, TIMEOUT};
use std::{
    env, thread,
    time::{Duration, Instant},
};

#[test]
fn invalid_users_fail_before_image_lookup() {
    let mut server = Server::start("bad-users");
    for user in ["-1:1", "1:65537", "65537", "1:2:3", ":", "a/b:1"] {
        let request = serde_json::json!({
            "Image": "missing", "User": user, "HostConfig":{"NetworkMode":"none"}
        });
        read_reply(
            server.request("POST", "/containers/create", &request.to_string()),
            400,
        );
    }
    server.shutdown();
}

#[test]
#[ignore = "requires a native rootfs and delegated subordinate IDs"]
fn missing_ownership_reports_recovery_and_seed_restores_mapped_launch() {
    if env::var("BOLT_TEST_USERMAP").as_deref() != Ok("1") {
        return;
    }
    let mut server = Server::with_demo("legacy-user");
    let digest = std::fs::read_to_string(server.base.join("tags/demo")).unwrap();
    std::fs::remove_file(server.base.join("owners").join(digest)).unwrap();
    let path = server.create_body(&serde_json::json!({
        "Image": "demo", "User": "1001:0", "HostConfig": {"NetworkMode":"none"},
        "Cmd": ["sh", "-ec", "test $(id -u) = 1001 && test $(id -g) = 0"]
    }));
    let start = format!("{path}/start");
    let error = server.call("POST", &start, 500);
    assert_eq!(
        error["message"],
        "non-root jobs need image ownership metadata, reimport or pull the image again"
    );
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_bolt"))
        .env("BOLT_HOME", &server.base)
        .args(["__seed", "demo"])
        .arg(env::var_os("BOLT_TEST_ROOTFS").unwrap())
        .status()
        .unwrap();
    assert!(status.success());
    server.call("POST", &start, 204);
    let exit = server.call("POST", &format!("{path}/wait"), 200);
    assert_eq!(exit["StatusCode"], 0);
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, native rootfs and delegated subordinate IDs"]
fn docker_mapped_user_survives_exec_and_restart() {
    if env::var("BOLT_TEST_USERMAP").as_deref() != Ok("1") {
        return;
    }
    let mut server = Server::with_demo("user-restart");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let id = docker(
        &server,
        &[
            "run",
            "-d",
            "--name",
            "mapped-worker",
            "--network",
            "none",
            "--pull",
            "never",
            "-u",
            "1001:1002",
            "demo",
            "sh",
            "-ec",
            r#"
            test "$(id -u):$(id -g)" = 1001:1002
            test "$(id -G)" = 1002
            echo ok >>/tmp/runs
            wc -l </tmp/runs
            exec sleep 300
        "#,
        ],
    );
    let id = id.trim();
    let path = format!("/containers/{id}");
    for n in [1, 2, 3] {
        if n > 1 {
            docker(&server, &["restart", "-t", "0", id]);
        }
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let [out, err] = server.logs(&path, "stdout=1&stderr=1", false);
            assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
            if out.ends_with(format!("{n}\n").as_bytes()) {
                break;
            }
            assert!(Instant::now() < deadline, "attempt {n}: {out:?}");
            thread::sleep(Duration::from_millis(10));
        }
        let details = server.call("GET", &format!("{path}/json"), 200);
        assert_eq!(details["Config"]["User"], "1001:1002");
        assert_eq!(details["State"]["Running"], true);
        let actual = docker(
            &server,
            &[
                "exec",
                id,
                "sh",
                "-ec",
                "id -u; id -g; stat -c %u:%g /tmp/runs; wc -l </tmp/runs",
            ],
        );
        assert_eq!(actual, format!("1001\n1002\n1001:1002\n{n}\n"));
    }
    docker(&server, &["rm", "-f", id]);
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, native rootfs and delegated subordinate IDs"]
fn docker_selects_named_users_and_extra_groups() {
    if env::var("BOLT_TEST_USERMAP").as_deref() != Ok("1") {
        return;
    }
    let mut server = Server::with_demo("user-names");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let run = ["run", "-d", "--name", "named", "--network", "none"];
    let options = ["--pull", "never", "-u", "mail", "--group-add", "audio"];
    let id = docker(
        &server,
        &[&run[..], &options, &["demo", "sleep", "300"]].concat(),
    );
    let id = id.trim();
    let details = server.call("GET", &format!("/containers/{id}/json"), 200);
    assert_eq!(details["Config"]["User"], "mail");
    assert_eq!(
        details["HostConfig"]["GroupAdd"],
        serde_json::json!(["audio"])
    );
    for (options, expected) in [
        (&[][..], "mail mail audio\n"),
        (&["-u", "root"], "root root audio\n"),
        (&["-u", "nobody:games"], "nobody games audio\n"),
    ] {
        let show = r#"echo "$(id -un) $(id -gn) $(id -Gn | tr ' ' '\n' | grep audio)""#;
        let args = [&["exec"], options, &[id, "sh", "-c", show]].concat();
        assert_eq!(docker(&server, &args), expected, "{options:?}");
    }
    docker(&server, &["rm", "-f", id]);
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, native rootfs and delegated subordinate IDs"]
fn docker_publishes_a_low_port_of_a_non_root_server() {
    use std::{io::Read, net::TcpStream};

    if env::var("BOLT_TEST_USERMAP").as_deref() != Ok("1") {
        return;
    }
    let mut server = Server::with_demo("low-port");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let run = ["run", "-d", "--network", "bolt-loopback", "-u", "1234"];
    let options = ["-p", "127.0.0.1::80", "--pull", "never", "demo"];
    let serve = "while true; do echo served | nc -l -p 80 >/dev/null; done";
    let id = docker(
        &server,
        &[&run[..], &options, &["sh", "-c", serve]].concat(),
    );
    let address = docker(&server, &["port", id.trim(), "80"]);
    let deadline = Instant::now() + TIMEOUT;
    let reply = loop {
        let mut reply = String::new();
        if let Ok(mut stream) = TcpStream::connect(address.trim()) {
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            stream.shutdown(std::net::Shutdown::Write).unwrap();
            let _ = stream.read_to_string(&mut reply);
        }
        if !reply.is_empty() {
            break reply;
        }
        assert!(Instant::now() < deadline, "no reply from {address}");
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(reply, "served\n");
    docker(&server, &["rm", "-f", id.trim()]);
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI and native rootfs"]
fn docker_capability_options_apply_to_run_and_exec() {
    let mut server = Server::with_demo("capabilities");
    if docker_command(&server, &[]).is_none() {
        return;
    }
    let show = "sed -n 's/^CapBnd:[[:space:]]*0*//p' /proc/self/status";
    let common = ["run", "-d", "--network", "none", "--pull", "never"];
    let start = |options: &[&str]| {
        let command = ["demo", "sleep", "300"];
        docker(&server, &[&common[..], options, &command].concat())
    };
    let id = start(&["--cap-drop", "ALL", "--cap-add", "NET_ADMIN"]);
    let id = id.trim();
    assert_eq!(docker(&server, &["exec", id, "sh", "-c", show]), "1000\n");
    let all = docker(&server, &["exec", "--privileged", id, "sh", "-c", show]);
    assert!(all.len() > 9, "{all}");
    let host = &server.call("GET", &format!("/containers/{id}/json"), 200)["HostConfig"];
    assert_eq!(host["CapAdd"], serde_json::json!(["CAP_NET_ADMIN"]));
    assert_eq!(host["CapDrop"], serde_json::json!(["ALL"]));
    assert_eq!(host["Privileged"], false);
    let other = start(&["--privileged", "--security-opt", "no-new-privileges"]);
    let other = other.trim();
    let check = "grep -q '^NoNewPrivs:[[:space:]]*1$' /proc/self/status && test -e /dev/kmsg";
    docker(&server, &["exec", other, "sh", "-c", check]);
    docker(&server, &["rm", "-f", id, other]);
    server.shutdown();
}

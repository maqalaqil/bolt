//! Docker CLI migration must preserve the selected identity on every launch.
use super::{docker, docker_command, read_reply, Server, TIMEOUT};
use std::{
    env, thread,
    time::{Duration, Instant},
};

#[test]
fn invalid_users_fail_before_image_lookup() {
    let mut server = Server::start("bad-users");
    for user in ["alice", "1", "1:0", "0:1", "-1:1", "1:65537", "1:2:3"] {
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

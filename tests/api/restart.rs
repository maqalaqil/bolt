//! Keep repeated launches bound to the original record and its storage.
use super::*;

fn wait_for_output(server: &Server, job: &str, expected: &[u8]) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let [stdout, _] = server.logs(job, "stdout=1", false);
        if stdout == expected {
            return;
        }
        assert!(Instant::now() < deadline, "unexpected output {stdout:?}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn restart_validates_options_before_start_and_rejects_auto_remove() {
    let mut server = Server::start("restart-policy");
    let digest = "a".repeat(64);
    fs::create_dir_all(server.base.join("images").join(&digest)).unwrap();
    fs::create_dir_all(server.base.join("tags")).unwrap();
    fs::write(server.base.join("tags/demo"), digest).unwrap();
    let job = server.create(&["true"], json!({"NetworkMode":"none"}));
    for invalid in ["unknown=1", "signal=garbage", "t=1&t=0", "t=-1", "t=601"] {
        server.call("POST", &format!("{job}/restart?{invalid}"), 400);
    }
    read_reply(
        server.request("POST", &format!("{job}/restart"), r#"{"t":1}"#),
        400,
    );
    assert_eq!(
        server.call("GET", &format!("{job}/json"), 200)["State"]["Status"],
        "created"
    );
    let disposable = server.create(&["true"], json!({"NetworkMode":"none", "AutoRemove":true}));
    server.call("POST", &format!("{disposable}/restart"), 409);
    assert_eq!(
        server.call("GET", &format!("{disposable}/json"), 200)["State"]["Status"],
        "created"
    );
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn repeated_start_preserves_writable_files_and_resolved_image_until_removal() {
    let mut server = Server::with_demo("restart-layer");
    let script = r#"
        n=0
        if test -f /tmp/attempt; then n=$(cat /tmp/attempt); fi
        n=$((n + 1))
        echo "$n" >/tmp/attempt || exit 77
        echo "$n"
        exit "$n"
    "#;
    let job = server.create(&["sh", "-c", script], json!({"NetworkMode":"none"}));
    let inspect = || server.call("GET", &format!("{job}/json"), 200);
    let original = inspect();
    let removed = server.subscribe(&job, "removed");
    for (i, action) in ["start", "start", "restart"].into_iter().enumerate() {
        server.call("POST", &format!("/v1.44{job}/{action}"), 204);
        assert_eq!(
            server.call("POST", &format!("{job}/wait"), 200)["StatusCode"],
            i + 1
        );
        let current = inspect();
        for key in ["Id", "Created", "Image", "Name", "Config"] {
            assert_eq!(current[key], original[key]);
        }
        assert_eq!(current["State"]["ExitCode"], i + 1);
        if i == 0 {
            // A restart cannot consult the tag again, even if removed.
            fs::remove_file(server.base.join("tags/demo")).unwrap();
        }
    }
    assert_eq!(server.logs(&job, "stdout=1", false)[0], b"1\n2\n3\n");
    server.call("DELETE", &job, 204);
    let result: Value = serde_json::from_reader(removed).unwrap();
    assert_eq!(result["StatusCode"], 3);
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn graceful_restart_isolates_waiters_followers_and_exec_ids() {
    let mut server = Server::with_demo("restart-watchers");
    let script = r#"
        trap 'echo stopped; exit 27' HUP
        echo ready
        while :; do sleep 0.02; done
    "#;
    let job = server.create(
        &["sh", "-c", script],
        json!({"NetworkMode":"none","ReadonlyRootfs":true}),
    );
    server.call("POST", &format!("{job}/start"), 204);
    wait_for_output(&server, &job, b"ready\n");
    let old = server.call("GET", &format!("{job}/json"), 200);
    let waiting = server.next_exit(&job);
    let following = server.follow(&job, "stdout=1&tail=0");
    let exec = server.exec_create(&job, json!({"Cmd":["true"]}));
    server.call("POST", &format!("{job}/restart?signal=HUP&t=0&t=1"), 400);
    server.call("POST", &format!("{job}/restart?signal=HUP&t=3"), 204);
    wait_for_output(&server, &job, b"ready\nstopped\nready\n");
    assert_eq!(finish_log(following)[0], b"stopped\n");
    let status: Value = serde_json::from_reader(waiting).unwrap();
    assert_eq!(status["StatusCode"], 27);
    let new = server.call("GET", &format!("{job}/json"), 200);
    assert_eq!(old["Id"], new["Id"]);
    assert_ne!(old["State"]["StartedAt"], new["State"]["StartedAt"]);
    assert_eq!(new["State"]["Running"], true);
    assert_eq!(new["State"]["FinishedAt"], "0001-01-01T00:00:00Z");
    assert_eq!(new["State"]["ExitCode"], 0);
    server.call("GET", &format!("{exec}/json"), 404);
    read_reply(
        server.request("POST", &format!("{exec}/start"), r#"{"Detach":true}"#),
        404,
    );
    server.call("POST", &format!("{job}/kill"), 204);
    assert_eq!(
        server.call("POST", &format!("{job}/wait"), 200)["StatusCode"],
        137
    );
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn restart_is_daemon_owned_and_a_later_stop_cancels_relaunch() {
    let mut server = Server::with_demo("restart-disconnect");
    let script = r#"
        trap 'echo flushing' TERM
        echo ready
        while :; do sleep 0.02; done
    "#;
    let job = server.create(
        &["sh", "-c", script],
        json!({"NetworkMode":"none","ReadonlyRootfs":true}),
    );
    server.call("POST", &format!("{job}/start"), 204);
    wait_for_output(&server, &job, b"ready\n");
    let request = server.request("POST", &format!("{job}/restart?t=1"), "");
    wait_for_output(&server, &job, b"ready\nflushing\n");
    drop(request);
    server.call("POST", &format!("{job}/rename?name=renamed"), 204);
    wait_for_output(&server, &job, b"ready\nflushing\nready\n");
    let request = server.request("POST", "/containers/renamed/restart?t=30", "");
    wait_for_output(&server, &job, b"ready\nflushing\nready\nflushing\n");
    server.call("POST", &format!("{job}/restart"), 409);
    server.call("POST", &format!("{job}/stop?t=0"), 204);
    read_reply(request, 409);
    assert_eq!(
        server.call("GET", &format!("{job}/json"), 200)["State"]["Status"],
        "exited"
    );
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux rootless networking"]
fn port_collision_keeps_old_status_and_log_for_retry() {
    use std::net::{Ipv4Addr, TcpListener};
    let mut server = Server::with_demo("restart-port");
    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = held.local_addr().unwrap();
    let job = server.create_body(&json!({
        "Image":"demo", "Cmd":["sh","-c","echo done; exit 19"],
        "ExposedPorts":{"8080/tcp":{}},
        "HostConfig":{"NetworkMode":"bolt-loopback","ReadonlyRootfs":true,
            "PortBindings":{"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":addr.port().to_string()}]}}
    }));
    release_port(held);
    let start = format!("{job}/start");
    let wait = format!("{job}/wait");
    server.call("POST", &start, 204);
    assert_eq!(server.call("POST", &wait, 200)["StatusCode"], 19);
    let held = TcpListener::bind(addr).unwrap();
    server.call("POST", &start, 500);
    assert_eq!(server.call("POST", &wait, 200)["StatusCode"], 19);
    assert_eq!(server.logs(&job, "stdout=1", false)[0], b"done\n");
    release_port(held);
    server.call("POST", &start, 204);
    assert_eq!(server.call("POST", &wait, 200)["StatusCode"], 19);
    assert_eq!(server.logs(&job, "stdout=1", false)[0], b"done\ndone\n");
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS, BOLT_TEST_DOCKER_CLI and Linux user namespaces"]
fn docker_restart_and_start_preserve_mutations_and_volume() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("restart-docker");
    let job = server.create(
        &[
            "sh",
            "-c",
            r#"
            if test -f /tmp/ran; then cat /tmp/ran; fi
            echo again >>/tmp/ran
            echo mounted >>/state/data
            echo ready
            exec sleep 60
        "#,
        ],
        json!({"NetworkMode":"none","Binds":["data:/state"]}),
    );
    let id = job.strip_prefix("/containers/").unwrap();
    docker(&server, &["start", id]);
    wait_for_output(&server, &job, b"ready\n");
    docker(&server, &["restart", "-t", "0", id]);
    wait_for_output(&server, &job, b"ready\nagain\nready\n");
    docker(&server, &["stop", "-t", "0", id]);
    docker(&server, &["start", id]);
    wait_for_output(&server, &job, b"ready\nagain\nready\nagain\nagain\nready\n");
    docker(&server, &["kill", id]);
    docker(&server, &["rm", id]);
    let reader = server.create(
        &["cat", "/state/data"],
        json!({"NetworkMode":"none","Binds":["data:/state"]}),
    );
    server.call("POST", &format!("{reader}/start"), 204);
    assert_eq!(
        server.call("POST", &format!("{reader}/wait"), 200)["StatusCode"],
        0
    );
    assert_eq!(
        server.logs(&reader, "stdout=1", false)[0],
        b"mounted\nmounted\nmounted\n"
    );
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn each_start_gets_a_fresh_stdin_once_channel() {
    let mut server = Server::with_demo("restart-stdin");
    let job = server.create_body(&json!({
        "Image":"demo", "Cmd":["cat"], "OpenStdin":true, "StdinOnce":true,
        "HostConfig":{"NetworkMode":"none","ReadonlyRootfs":true}
    }));
    for attempt in [b"one", b"two"] {
        server.call("POST", &format!("{job}/start"), 204);
        let mut io = server.upgrade(&format!("{job}/attach?stream=1&stdin=1&stdout=1"), "", 101);
        io.write_all(attempt).unwrap();
        io.shutdown(std::net::Shutdown::Write).unwrap();
        let mut body = Vec::new();
        io.read_to_end(&mut body).unwrap();
        assert_eq!(demux(&body)[0], attempt);
        assert_eq!(
            server.call("POST", &format!("{job}/wait"), 200)["StatusCode"],
            0
        );
    }
    assert_eq!(server.logs(&job, "stdout=1", false)[0], b"onetwo");
    server.shutdown();
}

// Prepared workers copy their settings from an earlier container. Starting a
// long series must leave every one of them with its own files.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_series_of_containers_keeps_separate_files_for_restart() {
    let mut server = Server::with_demo("restart-series");
    let jobs: Vec<_> = (0..48)
        .map(|n| {
            let script = format!("test -f /own || {{ echo {n} >/own; exit 0; }}; exit $(cat /own)");
            let job = server.launch(&["sh", "-c", &script]);
            let status = server.call("POST", &format!("{job}/wait"), 200);
            assert_eq!(status["StatusCode"], 0);
            job
        })
        .collect();
    for (n, job) in jobs.iter().enumerate() {
        server.call("POST", &format!("{job}/start"), 204);
        let status = server.call("POST", &format!("{job}/wait"), 200);
        assert_eq!(status["StatusCode"], n, "container {n} lost its files");
    }
    server.shutdown();
}

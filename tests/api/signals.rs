//! Drive the same daemon with raw HTTP and a real Docker client. Wait for
//! the shell's readiness marker before sending any catchable signal to PID 1.
use super::*;

pub(super) fn wait_for_log(server: &Server, job: &str, marker: &str) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let [stdout, stderr] = server.logs(job, "stdout=1&stderr=1", false);
        let output = String::from_utf8_lossy(&stdout);
        if output.lines().any(|line| line == marker) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "missing {marker:?} in {output:?}, errors: {:?}",
            String::from_utf8_lossy(&stderr)
        );
        thread::sleep(Duration::from_millis(5));
    }
}

const TRAPS: &str = r#"
    trap 'echo caught-int' INT
    trap 'echo caught-usr1' USR1
    trap 'echo finished; exit 17' HUP
    trap 'echo stopped; exit 23' TERM
    echo ready
    while :; do sleep 0.02; done
"#;

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn forwarded_signals_and_graceful_shutdown_keep_status_and_final_output() {
    let mut server = Server::with_demo("signals");
    let job = server.create(&["/bin/sh", "-c", TRAPS], json!({"NetworkMode":"none"}));
    server.call("POST", &format!("{job}/stop"), 304);
    server.call("POST", &format!("{job}/kill"), 409);
    server.call("POST", &format!("{job}/start"), 204);
    wait_for_log(&server, &job, "ready");
    for suffix in [
        "kill?signal=0",
        "stop?t=-1",
        "stop?t=601",
        "stop?signal=NO&t=0",
        "kill?signal=HUP&signal=KILL",
    ] {
        server.call("POST", &format!("{job}/{suffix}"), 400);
    }
    server.call("POST", &format!("{job}/kill?signal=sigusr1"), 204);
    wait_for_log(&server, &job, "caught-usr1");
    server.call("POST", &format!("{job}/kill?signal=2"), 204);
    wait_for_log(&server, &job, "caught-int");
    let waiter = server.next_exit(&job);
    server.call("POST", &format!("{job}/stop?signal=HUP&t=3"), 204);
    let exit: Value = serde_json::from_reader(waiter).unwrap();
    assert_eq!(exit["StatusCode"], 17);
    assert_eq!(
        server.logs(&job, "stdout=1", false)[0],
        b"ready\ncaught-usr1\ncaught-int\nfinished\n"
    );
    server.call("POST", &format!("{job}/stop"), 304);
    server.call("POST", &format!("{job}/kill"), 409);

    let job = server.create(
        &["/bin/sh", "-c", TRAPS],
        json!({"NetworkMode":"none","AutoRemove":true}),
    );
    let waiter = server.subscribe(&job, "removed");
    server.call("POST", &format!("{job}/start"), 204);
    wait_for_log(&server, &job, "ready");
    let output = server.follow(&job, "stdout=1&tail=0");
    server.call("POST", &format!("{job}/stop"), 204);
    server.call("GET", &format!("{job}/json"), 404);
    let exit: Value = serde_json::from_reader(waiter).unwrap();
    assert_eq!(exit["StatusCode"], 23);
    assert_eq!(finish_log(output)[0], b"stopped\n");
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn stop_deadlines_survive_disconnect_and_never_block_other_requests() {
    let mut server = Server::with_demo("deadlines");
    for expedite in [true, false] {
        let script = r#"
            trap 'echo flushing' TERM
            echo ready
            while :; do sleep 0.02; done
        "#;
        let job = server.launch(&["/bin/sh", "-c", script]);
        wait_for_log(&server, &job, "ready");
        let timeout = if expedite { 30 } else { 1 };
        let began = Instant::now();
        let pending = server.request("POST", &format!("{job}/stop?t={timeout}"), "");
        wait_for_log(&server, &job, "flushing");
        let status = server.call("GET", &format!("{job}/json"), 200);
        assert_eq!(status["State"]["Running"], true);
        let other = server.launch(&["/bin/true"]);
        assert_eq!(
            server.call("POST", &format!("{other}/wait"), 200)["StatusCode"],
            0
        );
        if expedite {
            let second = server.request("POST", &format!("{job}/stop?t=40"), "");
            server.call("GET", "/version", 200);
            server.call("POST", &format!("{job}/stop?t=0"), 204);
            read_reply(pending, 204);
            read_reply(second, 204);
        } else {
            drop(pending);
        }
        assert_eq!(
            server.call("POST", &format!("{job}/wait"), 200)["StatusCode"],
            137
        );
        if !expedite {
            assert!(began.elapsed() >= Duration::from_secs(1));
        }
    }
    server.shutdown();
}

/// Takes longer than a second to save its state, like a database.
const SLOW: &str = r#"
    trap 'sleep 2; echo saved >>/state/done; exit 0' TERM
    echo ready
    while :; do sleep 0.02; done
"#;

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn containers_have_ten_seconds_to_stop_unless_told_otherwise() {
    let mut server = Server::with_demo("stop-time");
    let host = json!({"NetworkMode":"none","Binds":["state:/state"]});
    let saved = server.base.join("volumes/state/done");
    let job = server.create(&["/bin/sh", "-c", SLOW], host.clone());
    server.call("POST", &format!("{job}/start"), 204);
    wait_for_log(&server, &job, "ready");
    server.call("POST", &format!("{job}/stop"), 204);
    let state = server.call("GET", &format!("{job}/json"), 200)["State"].clone();
    assert_eq!(state["ExitCode"], 0);
    assert_eq!(fs::read_to_string(&saved).unwrap(), "saved\n");

    // One that exits on the signal does not wait for anything.
    let script = "trap 'exit 5' TERM; echo ready; while :; do sleep 0.02; done";
    let quick = server.launch(&["/bin/sh", "-c", script]);
    wait_for_log(&server, &quick, "ready");
    let began = Instant::now();
    server.call("POST", &format!("{quick}/stop"), 204);
    assert!(began.elapsed() < Duration::from_secs(1));

    // The server gives all of them their time at once when it stops itself.
    server.call("POST", &format!("{job}/start"), 204);
    for _ in 0..2 {
        let stuck = server.create_body(&json!({
            "Image":"demo", "StopTimeout":3, "HostConfig":{"NetworkMode":"none"},
            "Cmd":["/bin/sh", "-c", "trap '' TERM; echo ready; while :; do sleep 0.02; done"]
        }));
        server.call("POST", &format!("{stuck}/start"), 204);
        wait_for_log(&server, &stuck, "ready");
    }
    let deadline = Instant::now() + TIMEOUT;
    while server.logs(&job, "stdout=1", false)[0] != b"ready\nready\n" {
        assert!(
            Instant::now() < deadline,
            "the container did not start again"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let began = Instant::now();
    // SAFETY: the server child has not been reaped.
    assert_eq!(
        unsafe { libc::kill(server.process.id() as _, libc::SIGTERM) },
        0
    );
    thread::sleep(Duration::from_millis(300));
    let refused = UnixStream::connect(server.base.join("api.sock")).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused);
    assert!(server.process.wait().unwrap().success());
    let took = began.elapsed();
    assert!(
        took >= Duration::from_secs(3) && took < Duration::from_secs(5),
        "{took:?}"
    );
    assert_eq!(fs::read_to_string(&saved).unwrap(), "saved\nsaved\n");
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_second_signal_ends_the_wait_for_containers() {
    let mut server = Server::with_demo("stop-force");
    server.launch(&["/bin/sleep", "60"]);
    let pid = server.process.id() as _;
    let began = Instant::now();
    // SAFETY: the server child has not been reaped.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    thread::sleep(Duration::from_millis(500));
    assert!(server.process.try_wait().unwrap().is_none());
    // SAFETY: as above.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    assert!(server.process.wait().unwrap().success());
    assert!(began.elapsed() < Duration::from_secs(3));
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS, BOLT_TEST_DOCKER_CLI and Linux user namespaces"]
fn docker_client_forwards_signals_and_accepts_stop_timeouts() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("docker-signals");
    let command = |args: &[&str]| docker_command(&server, args).unwrap();
    let job = server.launch(&["/bin/sh", "-c", TRAPS]);
    let id = job.strip_prefix("/containers/").unwrap();
    wait_for_log(&server, &job, "ready");
    for (args, marker) in [
        (["kill", "-s", "USR1", id], "caught-usr1"),
        (["stop", "-t", "2", id], "stopped"),
    ] {
        let result = command(&args).output().unwrap();
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        wait_for_log(&server, &job, marker);
    }

    let result = command(&[
        "run",
        "-d",
        "--network",
        "none",
        "--pull",
        "never",
        "--stop-signal",
        "HUP",
        "--stop-timeout",
        "3",
        "demo",
        "/bin/sh",
        "-c",
        TRAPS,
    ])
    .output()
    .unwrap();
    assert!(result.status.success(), "{result:?}");
    let id = std::str::from_utf8(&result.stdout).unwrap().trim();
    let job = format!("/containers/{id}");
    wait_for_log(&server, &job, "ready");
    let inspect = server.call("GET", &format!("{job}/json"), 200);
    assert_eq!(inspect["Config"]["StopSignal"], "HUP");
    assert_eq!(inspect["Config"]["StopTimeout"], 3);
    let result = command(&["stop", id]).output().unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        server.call("POST", &format!("{job}/wait"), 200)["StatusCode"],
        17
    );

    let mut proxy = command(&[
        "run",
        "--rm",
        "--name",
        "proxy-test",
        "--network",
        "none",
        "--pull",
        "never",
        "demo",
        "/bin/sh",
        "-c",
        "trap 'echo interrupted; exit 42' INT; echo ready; while :; do sleep 0.02; done",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let deadline = Instant::now() + TIMEOUT;
    let mut ready = [libc::pollfd {
        fd: proxy.stdout.as_ref().unwrap().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }];
    // SAFETY: the live child owns the pipe, and ready has one writable slot.
    assert_eq!(
        unsafe { libc::poll(ready.as_mut_ptr(), 1, TIMEOUT.as_millis() as i32) },
        1
    );
    let mut marker = [0u8; 6];
    proxy
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut marker)
        .unwrap();
    assert_eq!(&marker, b"ready\n");
    // SAFETY: the unreaped client child pins this PID.
    assert_eq!(unsafe { libc::kill(proxy.id() as _, libc::SIGINT) }, 0);
    while proxy.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = proxy.kill();
            let _ = proxy.wait();
            panic!("Docker did not relay SIGINT");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let result = proxy.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(42), "{result:?}");
    assert_eq!(result.stdout, b"interrupted\n");
    server.call("GET", "/containers/proxy-test/json", 404);
    server.shutdown();
}

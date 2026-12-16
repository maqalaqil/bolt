//! Containers that ask for an init process with `HostConfig.Init`.
use super::{signals::wait_for_log, *};

const WAIT: &str = "while ! test -e /tmp/go; do sleep 0.01; done";

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn an_init_process_passes_signals_on_and_reaps_orphans() {
    let mut server = Server::with_demo("init");
    let host = json!({"NetworkMode":"none","Init":true});
    // Without an init process, sleep is PID 1 and ignores this signal.
    let job = server.create(&["sh", "-c", "echo ready; exec sleep 300"], host.clone());
    server.call("POST", &format!("{job}/start"), 204);
    wait_for_log(&server, &job, "ready");
    let details = server.call("GET", &format!("{job}/json"), 200);
    assert_eq!(details["HostConfig"]["Init"], true);
    let waiter = server.next_exit(&job);
    server.call("POST", &format!("{job}/kill?signal=TERM"), 204);
    let exit: Value = serde_json::from_reader(waiter).unwrap();
    assert_eq!(exit["StatusCode"], 143);

    let script = r#"
        test "$(cat /proc/1/comm)" = bolt-init
        test "$$" != 1
        test "$PPID" = 1
        # The shell's child ends first and leaves its own child to PID 1.
        sh -c 'sleep 0.05 & echo $! >/tmp/orphan'
        while test -e /proc/$(cat /tmp/orphan); do sleep 0.01; done
        echo reaped
        exit 6
    "#;
    let job = server.create(&["sh", "-ec", script], host);
    let waiter = server.next_exit(&job);
    server.call("POST", &format!("{job}/start"), 204);
    let exit: Value = serde_json::from_reader(waiter).unwrap();
    let [stdout, stderr] = server.logs(&job, "stdout=1&stderr=1", false);
    assert_eq!(stdout, b"reaped\n", "{}", String::from_utf8_lossy(&stderr));
    assert_eq!(exit["StatusCode"], 6);
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_command_that_cannot_start_reports_docker_s_status() {
    let mut server = Server::with_demo("init-missing");
    let job = server.create(
        &["/missing"],
        json!({"NetworkMode":"none","Init":true,"ReadonlyRootfs":true}),
    );
    let waiter = server.next_exit(&job);
    let mut reply = server.request("POST", &format!("{job}/start"), "");
    reply.read_to_end(&mut Vec::new()).unwrap();
    let exit: Value = serde_json::from_reader(waiter).unwrap();
    let [_, stderr] = server.logs(&job, "stderr=1", false);
    let stderr = String::from_utf8_lossy(&stderr);
    assert_eq!(exit["StatusCode"], 127, "{stderr}");
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn init_jobs_never_use_prepared_workers_of_other_jobs() {
    let mut server = Server::with_demo("init-burst");
    // Enough offline starts for the server to prepare workers.
    for _ in 0..80 {
        let job = server.launch(&["true"]);
        server.call("POST", &format!("{job}/wait"), 200);
        server.call("DELETE", &job, 204);
    }
    let job = server.create(
        &["sh", "-c", &format!("echo ready; {WAIT}; cat /proc/1/comm")],
        json!({"NetworkMode":"none","Init":true}),
    );
    server.call("POST", &format!("{job}/start"), 204);
    wait_for_log(&server, &job, "ready");
    let exec = server.request(
        "POST",
        &format!("{job}/exec"),
        &json!({"Cmd":["touch","/tmp/go"]}).to_string(),
    );
    let exec = read_reply(exec, 201);
    let started = server.request(
        "POST",
        &format!("/exec/{}/start", exec["Id"].as_str().unwrap()),
        &json!({"Detach":true}).to_string(),
    );
    read_reply(started, 200);
    server.call("POST", &format!("{job}/wait"), 200);
    let [stdout, _] = server.logs(&job, "stdout=1", false);
    assert_eq!(stdout, b"ready\nbolt-init\n");
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn init_starts_while_the_server_has_many_clients() {
    let mut server = Server::with_demo("init-clients");
    let clients: Vec<UnixStream> = (0..110).map(|_| server.connect()).collect();
    let files = format!("/proc/{}/fd", server.process.id());
    let deadline = Instant::now() + TIMEOUT;
    while fs::read_dir(&files).unwrap().count() <= clients.len() {
        assert!(Instant::now() < deadline, "the server accepts no clients");
        thread::sleep(Duration::from_millis(5));
    }
    let job = server.create(
        &["sh", "-c", "cat /proc/1/comm; ls /proc/1/fd"],
        json!({"NetworkMode":"none","Init":true}),
    );
    let waiter = server.next_exit(&job);
    server.call("POST", &format!("{job}/start"), 204);
    let exit: Value = serde_json::from_reader(waiter).unwrap();
    let [stdout, stderr] = server.logs(&job, "stdout=1&stderr=1", false);
    assert_eq!(
        exit["StatusCode"],
        0,
        "{}",
        String::from_utf8_lossy(&stderr)
    );
    assert_eq!(String::from_utf8_lossy(&stdout), "bolt-init\n0\n1\n2\n");
    server.shutdown();
}

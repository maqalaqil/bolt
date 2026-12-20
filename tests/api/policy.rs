//! Restart policies, compared with the answers of Docker Engine 29.10.2.
use super::*;

impl Server {
    fn policy(&self, name: &str, retries: u32, script: &str) -> String {
        let policy = json!({"Name":name,"MaximumRetryCount":retries});
        let host = json!({"NetworkMode":"none","RestartPolicy":policy});
        let job = self.create(&["sh", "-c", script], host);
        self.call("POST", &format!("{job}/start"), 204);
        job
    }

    fn info(&self, job: &str) -> Value {
        self.call("GET", &format!("{job}/json"), 200)
    }

    fn until(&self, job: &str, what: &str, accept: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let info = self.info(job);
            if accept(&info) {
                return info;
            }
            assert!(Instant::now() < deadline, "{what}: {}", info["State"]);
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn lines(&self, job: &str) -> usize {
        let [out, _] = self.history(job, "stdout=1");
        out.lines().count()
    }

    fn next(&mut self) {
        // One signal only, because a second one kills the containers.
        // SAFETY: the server child remains ours until try_wait below.
        let sent = unsafe { libc::kill(self.process.id() as _, libc::SIGTERM) };
        assert_eq!(sent, 0);
        let deadline = Instant::now() + TIMEOUT;
        while self.process.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "the server did not stop");
            thread::sleep(Duration::from_millis(5));
        }
        self.process = Self::spawn(&self.base, &[]);
        self.await_socket();
    }
}

fn status(info: &Value) -> &str {
    info["State"]["Status"].as_str().unwrap()
}

const SERVICE: &str = "echo run; trap 'echo bye; exit 0' TERM; while :; do sleep 0.02; done";

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn failures_are_retried_with_a_growing_delay_up_to_the_limit() {
    let server = Server::with_demo("policy-failure");
    let start = Instant::now();
    let job = server.policy("on-failure", 3, "echo run; echo x >>/n; exit 4");
    let info = server.until(&job, "retries", |i| {
        status(i) == "exited" && i["RestartCount"] == 3
    });
    // 100, 200 and 400 ms.
    assert!(start.elapsed() >= Duration::from_millis(700));
    assert_eq!(info["State"]["ExitCode"], 4);
    assert_eq!(
        info["HostConfig"]["RestartPolicy"],
        json!({"Name":"on-failure","MaximumRetryCount":3})
    );
    assert_eq!(server.lines(&job), 4);
    let again = server.policy("on-failure", 0, "exit 0");
    server.until(&again, "success", |i| status(i) == "exited");
    thread::sleep(Duration::from_millis(200));
    let info = server.info(&again);
    assert!(status(&info) == "exited" && info["RestartCount"] == 0);
    // Files stay, and somebody who starts it again gets new attempts.
    server.call("POST", &format!("{job}/start"), 204);
    server.until(&job, "new retries", |i| {
        status(i) == "exited" && i["RestartCount"] == 3
    });
    assert_eq!(server.lines(&job), 8);
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_container_between_two_attempts_can_be_stopped_started_and_removed() {
    let server = Server::with_demo("policy-between");
    let job = server.policy("always", 0, "echo run");
    let restarting = |i: &Value| status(i) == "restarting" && i["RestartCount"].as_u64() > Some(3);
    let info = server.until(&job, "backoff", restarting);
    assert!(info["State"]["Running"] == true && info["State"]["Restarting"] == true);
    assert_eq!(info["State"]["Pid"], 0);
    let listed = server.call("GET", "/containers/json", 200);
    assert_eq!(listed[0]["State"], "restarting");
    assert!(listed[0]["Status"]
        .as_str()
        .unwrap()
        .starts_with("Restarting (0)"));
    let pruned = read_reply(server.request("POST", "/containers/prune", ""), 200);
    assert_eq!(pruned["ContainersDeleted"], json!([]));
    let denied = server.call("DELETE", &job, 409);
    assert!(denied["message"]
        .as_str()
        .unwrap()
        .contains("is restarting"));
    let exec = server.request("POST", &format!("{job}/exec"), r#"{"Cmd":["true"]}"#);
    let denied = read_reply(exec, 409);
    assert!(denied["message"]
        .as_str()
        .unwrap()
        .contains("is restarting"));

    server.call("POST", &format!("{job}/stop"), 204);
    let lines = server.lines(&job);
    thread::sleep(Duration::from_secs(1));
    let info = server.info(&job);
    assert!(status(&info) == "exited" && info["State"]["Running"] == false);
    assert_eq!(server.lines(&job), lines);

    server.call("POST", &format!("{job}/start"), 204);
    server.until(&job, "backoff", restarting);
    server.call("POST", &format!("{job}/kill"), 204);
    assert_eq!(status(&server.info(&job)), "exited");
    server.call("POST", &format!("{job}/start"), 204);
    server.until(&job, "backoff", restarting);
    server.call("DELETE", &format!("{job}?force=1"), 204);
    server.call("GET", &format!("{job}/json"), 404);
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn only_a_wish_to_stop_overrides_the_policy() {
    let server = Server::with_demo("policy-signals");
    let script = format!("trap 'exit 3' USR1; {SERVICE}");
    let job = server.policy("always", 0, &script);
    let runs = |count: usize| server.until(&job, "run", |_| server.lines(&job) >= count);
    runs(1);
    server.call("POST", &format!("{job}/kill?signal=USR1"), 204);
    runs(2);
    assert_eq!(server.info(&job)["RestartCount"], 1);
    for (action, code) in [("kill?signal=TERM", 0), ("kill", 137), ("stop", 0)] {
        let before = server.lines(&job);
        server.call("POST", &format!("{job}/{action}"), 204);
        let info = server.until(&job, action, |i| status(i) == "exited");
        thread::sleep(Duration::from_millis(250));
        assert_eq!(status(&server.info(&job)), "exited", "{action}");
        assert_eq!(info["State"]["ExitCode"], code, "{action}");
        let lines = server.lines(&job);
        server.call("POST", &format!("{job}/start"), 204);
        runs(lines.max(before) + 1);
    }
    server.call("POST", &format!("{job}/restart"), 204);
    let info = server.until(&job, "restart", |i| status(i) == "running");
    assert_eq!(info["RestartCount"], 0);
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_policy_retry_is_counted_while_running_and_after_recovery() {
    for rule in ["always", "unless-stopped"] {
        let mut server = Server::with_demo(rule);
        let job = server.policy(
            rule,
            0,
            &format!("if ! test -e /once; then touch /once; exit 7; fi; {SERVICE}"),
        );
        server.until(&job, "retry", |_| server.lines(&job) == 1);
        let info = server.info(&job);
        assert_eq!(status(&info), "running");
        assert_eq!(info["RestartCount"], 1);
        server.next();
        let info = server.until(&job, "recovery", |i| status(i) == "running");
        assert_eq!(info["RestartCount"], 1);
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn the_next_server_continues_what_was_running() {
    let mut server = Server::with_demo("policy-server");
    let jobs: Vec<_> = [
        "always",
        "unless-stopped",
        "on-failure",
        "no",
        "always",
        "unless-stopped",
    ]
    .iter()
    .enumerate()
    .map(|(i, name)| {
        let job = server.policy(name, 0, &format!("echo {i} >>/n; {SERVICE}"));
        server.until(&job, "first run", |_| server.lines(&job) == 1);
        job
    })
    .collect();
    let policy = json!({"NetworkMode":"none","RestartPolicy":{"Name":"always"}});
    let created = server.create(&["true"], policy);
    // As in Docker, only "always" ignores that somebody stopped it.
    for job in &jobs[4..] {
        server.call("POST", &format!("{job}/stop"), 204);
    }
    server.next();
    for (job, runs) in jobs.iter().zip([2, 2, 1, 1, 2, 1]) {
        let expected = if runs == 2 { "running" } else { "exited" };
        let info = server.until(job, "second run", |i| status(i) == expected);
        assert!(info["State"]["ExitCode"] == 0, "stopped by its own handler");
        server.until(job, "output", |_| {
            server.lines(job) == 2 * runs - usize::from(runs == 2)
        });
    }
    assert_eq!(status(&server.info(&created)), "created");

    // A server that is killed leaves every container without a result.
    server.replace(true, &[]);
    for job in &jobs[..2] {
        server.until(job, "third run", |i| status(i) == "running");
    }
    assert_eq!(status(&server.info(&jobs[3])), "exited");
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_second_signal_ends_the_wait_for_containers() {
    let mut server = Server::with_demo("policy-force");
    let body = json!({"Image":"demo","Cmd":["sh","-c","trap : TERM; echo run; while :; do sleep 0.02; done"],
        "StopTimeout":60,"HostConfig":{"NetworkMode":"none"}});
    let job = server.create_body(&body);
    server.call("POST", &format!("{job}/start"), 204);
    server.until(&job, "run", |_| server.lines(&job) == 1);
    let pid = server.process.id() as i32;
    let start = Instant::now();
    // SAFETY: the child is not reaped before the loop below.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    thread::sleep(Duration::from_millis(300));
    assert!(
        server.process.try_wait().unwrap().is_none(),
        "it still waits"
    );
    server.shutdown();
    assert!(start.elapsed() < Duration::from_secs(5));
}

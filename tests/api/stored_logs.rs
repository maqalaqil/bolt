//! Output on disk: everything a container printed, across restarts of the
//! container and the server, and within the limits that the user chose.
use super::*;

const LINES: &str = "i=0; while [ $i -lt $1 ]; do echo line-$i; i=$((i+1)); done; echo problem >&2";

fn numbered(count: usize) -> String {
    (0..count).map(|i| format!("line-{i}\n")).collect()
}

impl Server {
    fn print(&self, count: &str, host: Value) -> String {
        let job = self.create(&["sh", "-c", LINES, "--", count], host);
        self.call("POST", &format!("{job}/start"), 204);
        let exit = self.call("POST", &format!("{job}/wait"), 200);
        assert_eq!(exit["StatusCode"], 0);
        job
    }

    fn again(&mut self) {
        self.shutdown();
        self.process = Self::spawn(&self.base, &[]);
        self.await_socket();
    }

    /// Read a finished or followed log until its end.
    pub(super) fn history(&self, job: &str, flags: &str) -> [String; 2] {
        let reply = files::response(self.request("GET", &format!("{job}/logs?{flags}"), ""));
        assert_eq!(
            reply.status,
            200,
            "{}",
            String::from_utf8_lossy(&reply.body)
        );
        demux(&reply.body).map(|part| String::from_utf8(part).unwrap())
    }
}

fn log_options(options: Value) -> Value {
    json!({"NetworkMode":"none","LogConfig":{"Type":"json-file","Config":options}})
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn long_output_is_complete_and_survives_the_server() {
    let mut server = Server::with_demo("logs-long");
    // Far more than the server keeps in memory.
    let job = server.print("60000", json!({"NetworkMode":"none"}));
    let expected = numbered(60000);
    for restarted in [false, true] {
        if restarted {
            server.again();
        }
        let [out, err] = server.history(&job, "stdout=1&stderr=1");
        assert!(out == expected, "{} of {} bytes", out.len(), expected.len());
        assert_eq!(err, "problem\n");
        let [out, err] = server.history(&job, "stdout=1&tail=2");
        assert_eq!(
            (out.as_str(), err.as_str()),
            ("line-59998\nline-59999\n", "")
        );
        let [out, _] = server.history(&job, "stdout=1&tail=1&timestamps=1");
        assert!(
            out.ends_with("Z line-59999\n") && out.starts_with("20"),
            "{out}"
        );
        assert_eq!(server.history(&job, "stdout=1&tail=0"), ["", ""]);
        assert_eq!(server.history(&job, "stdout=1&until=1")[0], "");
    }
    server.call("DELETE", &job, 204);
    // Removal is asynchronous. Only the store lock and writer may remain.
    server.eventually_empty("containers");
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn followers_see_each_line_once_while_files_rotate() {
    let server = Server::with_demo("logs-follow");
    let script = "i=0; while [ $i -lt 30000 ]; do echo line-$i; i=$((i+1)); done
        while ! test -e /tmp/go; do sleep 0.01; done
        while [ $i -lt 50000 ]; do echo line-$i; i=$((i+1)); done";
    let job = server.create(
        &["sh", "-c", script],
        log_options(json!({"max-size":"64k","max-file":"1000"})),
    );
    server.call("POST", &format!("{job}/start"), 204);
    let deadline = Instant::now() + 4 * TIMEOUT;
    while !server.history(&job, "stdout=1&tail=1")[0].contains("29999") {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    }
    let outputs: Vec<_> = thread::scope(|scope| {
        let readers: Vec<_> = (0..3)
            .map(|_| scope.spawn(|| server.history(&job, "stdout=1&follow=1")[0].clone()))
            .collect();
        thread::sleep(Duration::from_millis(100));
        let go = json!({"Cmd":["touch","/tmp/go"],"AttachStdout":true});
        let exec = server.exec_create(&job, go);
        read_reply(
            server.request("POST", &format!("{exec}/start"), r#"{"Detach":true}"#),
            200,
        );
        readers.into_iter().map(|r| r.join().unwrap()).collect()
    });
    let expected = numbered(50000);
    for out in outputs {
        assert!(out == expected, "{} of {} bytes", out.len(), expected.len());
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn followers_get_the_last_lines_of_a_removed_container_and_then_leave() {
    let server = Server::with_demo("logs-removed");
    for _ in 0..30 {
        let job = server.launch(&["sh", "-c", "sleep 0.05; echo last"]);
        let follower = server.follow(&job, "stdout=1");
        server.call("POST", &format!("{job}/wait"), 200);
        server.call("DELETE", &job, 204);
        assert_eq!(finish_log(follower)[0], b"last\n");
    }
    // Wait for the earlier readers, then track the new reader by PID.
    // Other children of the server can outlive the client.
    let deadline = Instant::now() + TIMEOUT;
    while server.file_helper().is_some() {
        assert!(Instant::now() < deadline, "an earlier reader remains");
        thread::sleep(Duration::from_millis(10));
    }
    let job = server.launch(&["sleep", "60"]);
    let follower = server.follow(&job, "stdout=1");
    let reader = server.file_helper().expect("missing log reader");
    let process = PathBuf::from(format!("/proc/{reader}"));
    drop(follower);
    let deadline = Instant::now() + TIMEOUT;
    while process.try_exists().unwrap() {
        assert!(Instant::now() < deadline, "log reader {reader} remains");
        thread::sleep(Duration::from_millis(10));
    }
    server.call("DELETE", &format!("{job}?force=1"), 204);
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn options_limit_the_disk_and_label_each_line() {
    let server = Server::with_demo("logs-options");
    let job = server.print(
        "20000",
        log_options(json!({"max-size":"16k","max-file":"2"})),
    );
    let [out, _] = server.history(&job, "stdout=1&details=1");
    assert!(
        out.len() < 60 << 10 && out.ends_with("line-19999\n"),
        "{}",
        out.len()
    );
    let size: u64 = fs::read_dir(server.base.join("containers"))
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_name().to_string_lossy().contains(".log"))
        .map(|entry| entry.metadata().unwrap().len())
        .sum();
    assert!(size > 0 && size < 120 << 10, "{size}");

    let body = json!({"Image":"demo","Cmd":["sh","-c","echo one; printf par; sleep 0.1; echo tial; echo err >&2"],
        "Labels":{"team":"web","x":"y"},"Env":["COLOR=blue"],
        "HostConfig":log_options(json!({"labels":"team,none","env":"COLOR"}))});
    let job = server.create_body(&body);
    server.call("POST", &format!("{job}/start"), 204);
    server.call("POST", &format!("{job}/wait"), 200);
    let [out, err] = server.history(&job, "stdout=1&stderr=1&details=1");
    assert_eq!(
        out,
        "COLOR=blue,team=web one\nCOLOR=blue,team=web partial\n"
    );
    assert_eq!(err, "COLOR=blue,team=web err\n");
    let info = server.call("GET", &format!("{job}/json"), 200);
    assert_eq!(info["HostConfig"]["LogConfig"]["Config"]["env"], "COLOR");

    let silent = server.print(
        "3",
        json!({"NetworkMode":"none","LogConfig":{"Type":"none"}}),
    );
    server.call("GET", &format!("{silent}/logs?stdout=1"), 501);
    for config in [
        json!({"Type":"syslog","Config":{}}),
        json!({"Type":"","Config":{"tag":"x"}}),
        json!({"Type":"","Config":{"max-size":"x"}}),
    ] {
        let body = json!({"Image":"demo","Cmd":["true"],"HostConfig":{"NetworkMode":"none","LogConfig":config}});
        read_reply(
            server.request("POST", "/containers/create", &body.to_string()),
            400,
        );
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS, BOLT_TEST_DOCKER_CLI and Linux user namespaces"]
fn docker_client_reads_stored_logs() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo("logs-docker");
    let script = "echo \"start $(cat /n 2>/dev/null)\"; echo x >>/n";
    docker(
        &server,
        &[
            "run",
            "-d",
            "--name",
            "web",
            "--network",
            "none",
            "--label",
            "team=web",
            "--log-opt",
            "labels=team",
            "--log-opt",
            "max-size=1m",
            "demo",
            "sh",
            "-c",
            script,
        ],
    );
    docker(&server, &["wait", "web"]);
    assert_eq!(docker(&server, &["logs", "web"]), "start \n");
    server.again();
    assert_eq!(docker(&server, &["logs", "web"]), "start \n");
    docker(&server, &["start", "web"]);
    docker(&server, &["wait", "web"]);
    assert_eq!(docker(&server, &["logs", "web"]), "start \nstart x\n");
    assert_eq!(
        docker(&server, &["logs", "--details", "--tail", "1", "web"]),
        "team=web start x\n"
    );
    assert_eq!(
        docker(&server, &["logs", "--tail", "-1", "-f", "web"]),
        "start \nstart x\n"
    );
    docker(&server, &["rm", "web"]);
}

//! Docker health checks of API containers.
use super::*;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn create(server: &Server, name: &str, health: Value, command: &str) {
    let body = json!({
        "Image":"demo", "Cmd":["sh", "-ec", command], "Healthcheck":health,
        "HostConfig":{"NetworkMode":"none"}
    });
    let path = format!("/containers/create?name={name}");
    let reply = server.request("POST", &path, &body.to_string());
    read_reply(reply, 201);
}

fn inspect(server: &Server, name: &str) -> Value {
    server.call("GET", &format!("/containers/{name}/json"), 200)
}

/// Wait until the health state satisfies a condition.
fn until(server: &Server, name: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let health = inspect(server, name)["State"]["Health"].clone();
        if done(&health) {
            return health;
        }
        assert!(Instant::now() < deadline, "{health}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn status(value: &'static str) -> impl Fn(&Value) -> bool {
    move |health| health["Status"] == value
}

fn listed(server: &Server, filter: &str) -> Vec<String> {
    let path = format!(r#"/containers/json?all=1&filters={{"health":["{filter}"]}}"#);
    let rows = server.call("GET", &path, 200);
    let mut names: Vec<_> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["Names"][0].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

const MS: u64 = 1_000_000;

/// User and system time of the server, in ticks of 10 ms.
fn processor_time(server: &Server) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", server.process.id())).unwrap();
    let fields: Vec<_> = stat
        .rsplit(')')
        .next()
        .unwrap()
        .split_whitespace()
        .collect();
    fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap()
}

#[test]
fn invalid_checks_are_refused_before_the_image_lookup() {
    let mut server = Server::start("health-invalid");
    for health in [
        json!({"Test":"true"}),
        json!({"Test":["true"]}),
        json!({"Test":["CMD","true"],"Interval":10}),
        json!({"Test":["CMD","true"],"Retries":-1}),
        json!({"Test":["CMD","true"],"Unknown":1}),
    ] {
        let body = json!({"Image":"none","Cmd":["true"],"Healthcheck":health,"HostConfig":{"NetworkMode":"none"}});
        read_reply(
            server.request("POST", "/containers/create", &body.to_string()),
            400,
        );
    }
    let reply = server.request("GET", r#"/containers/json?filters={"health":["odd"]}"#, "");
    read_reply(reply, 400);
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn checks_follow_the_container_and_keep_their_results() {
    let mut server = Server::with_demo_options("health", &[]);
    let check = json!({
        "Test":["CMD-SHELL","echo out; echo err >&2; test -e /ok"], "Interval":100*MS,
        "Timeout":5000*MS, "Retries":2
    });
    create(&server, "web", check.clone(), "exec sleep 60");
    create(&server, "plain", json!({"Test":["NONE"]}), "exec sleep 60");
    let before = inspect(&server, "web");
    assert_eq!(before["Config"]["Healthcheck"], check);
    assert_eq!(
        before["State"]["Health"],
        json!({"Status":"starting","FailingStreak":0,"Log":[]})
    );
    for name in ["web", "plain"] {
        server.call("POST", &format!("/containers/{name}/start"), 204);
    }
    let health = until(&server, "web", status("unhealthy"));
    assert!(health["FailingStreak"].as_u64().unwrap() >= 2, "{health}");
    assert_eq!(health["Log"][0]["ExitCode"], 1);
    assert_eq!(health["Log"][0]["Output"], "out\nerr\n");
    assert!(health["Log"][0]["End"].as_str() >= health["Log"][0]["Start"].as_str());
    assert!(inspect(&server, "plain")["State"]["Health"].is_null());
    assert_eq!(listed(&server, "unhealthy"), ["/web"]);
    assert_eq!(listed(&server, "none"), ["/plain"]);
    let rows = server.call("GET", "/containers/json", 200);
    let text = |index: usize| rows[index]["Status"].as_str().unwrap().to_owned();
    assert!(
        text(1).ends_with(" (unhealthy)") && !text(0).contains('('),
        "{rows}"
    );

    // It recovers, and only the last five results are kept.
    let exec = read_reply(
        server.request(
            "POST",
            "/containers/web/exec",
            &json!({"Cmd":["touch","/ok"]}).to_string(),
        ),
        201,
    );
    let path = format!("/exec/{}/start", exec["Id"].as_str().unwrap());
    read_reply(server.request("POST", &path, r#"{"Detach":true}"#), 200);
    until(&server, "web", status("healthy"));
    let health = until(&server, "web", |h| {
        h["Log"]
            .as_array()
            .is_some_and(|log| log.iter().all(|e| e["ExitCode"] == 0))
    });
    assert_eq!(health["FailingStreak"], 0);
    assert!(health["Log"].as_array().unwrap().len() <= 5);
    assert_eq!(listed(&server, "healthy"), ["/web"]);

    // Docker calls a stopped container unhealthy and starts over later.
    server.call("POST", "/containers/web/stop?t=0", 204);
    assert_eq!(
        inspect(&server, "web")["State"]["Health"]["Status"],
        "unhealthy"
    );
    server.call("POST", "/containers/web/start", 204);
    until(&server, "web", status("healthy"));
    for name in ["web", "plain"] {
        server.call("DELETE", &format!("/containers/{name}?force=1"), 204);
    }
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn slow_verbose_and_missing_probes_fail_without_harm() {
    let mut server = Server::with_demo_options("health-bad", &[]);
    let quick = |test: Value, timeout: u64| json!({"Test":test,"Interval":50*MS,"Timeout":timeout*MS,"Retries":1});
    create(
        &server,
        "slow",
        quick(json!(["CMD-SHELL", "echo part; sleep 60"]), 200),
        "exec sleep 60",
    );
    create(
        &server,
        "loud",
        quick(json!(["CMD-SHELL", "yes | head -c 300000"]), 10_000),
        "exec sleep 60",
    );
    create(
        &server,
        "missing",
        quick(json!(["CMD", "/no/such/program"]), 5000),
        "exec sleep 60",
    );
    for name in ["slow", "loud", "missing"] {
        server.call("POST", &format!("/containers/{name}/start"), 204);
    }
    let health = until(&server, "slow", status("unhealthy"));
    assert_eq!(health["Log"][0]["ExitCode"], -1);
    assert_eq!(
        health["Log"][0]["Output"],
        "Health check exceeded timeout (200ms): part\n"
    );
    let health = until(&server, "loud", status("healthy"));
    let output = health["Log"][0]["Output"].as_str().unwrap();
    assert!(
        output.len() == 4099 && output.ends_with("y\n..."),
        "{}",
        output.len()
    );
    // A probe without output must not keep the server busy while it runs.
    let silent = json!(["CMD-SHELL", "exec >&- 2>&-; exec sleep 3"]);
    create(&server, "silent", quick(silent, 10_000), "exec sleep 60");
    server.call("POST", "/containers/silent/start", 204);
    std::thread::sleep(Duration::from_millis(500));
    let before = processor_time(&server);
    std::thread::sleep(Duration::from_secs(1));
    let used = processor_time(&server) - before;
    assert!(used < 50, "the server used {used} ticks in a second");
    let health = until(&server, "missing", status("unhealthy"));
    assert!(health["Log"][0]["ExitCode"] != 0, "{health}");
    for name in ["slow", "loud", "missing", "silent"] {
        assert_eq!(inspect(&server, name)["State"]["Running"], true);
        server.call("DELETE", &format!("/containers/{name}?force=1"), 204);
    }
    server.shutdown();
}

/// The kernel keeps PID 1 until the server has reaped its probe. Each way to
/// end a container has to survive a probe that is running.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn containers_end_while_a_probe_is_running() {
    let mut server = Server::with_demo_options("health-end", &[]);
    let check = json!({"Test":["CMD","sleep","60"],"Interval":MS,"Timeout":60_000*MS});
    for (index, (method, action)) in [
        ("DELETE", "?force=1"),
        ("POST", "/kill"),
        ("POST", "/stop?t=0"),
        ("POST", "/stop?t=1"),
        ("POST", "/restart?t=0"),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("end{index}");
        create(&server, &name, check.clone(), "exec sleep 60");
        server.call("POST", &format!("/containers/{name}/start"), 204);
        std::thread::sleep(Duration::from_millis(200));
        let began = Instant::now();
        server.call(method, &format!("/containers/{name}{action}"), 204);
        if action == "/kill" {
            server.call("POST", &format!("/containers/{name}/wait"), 200);
        }
        assert!(
            began.elapsed() < Duration::from_secs(4),
            "{method} {action}"
        );
    }
    // The program itself exits, and so does the server.
    create(&server, "own", check.clone(), "sleep 1");
    server.call("POST", "/containers/own/start", 204);
    let reply = server.call("POST", "/containers/own/wait", 200);
    assert_eq!(reply["StatusCode"], 0);
    create(&server, "last", check, "exec sleep 60");
    server.call("POST", "/containers/last/start", 204);
    std::thread::sleep(Duration::from_millis(200));
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn failures_in_the_start_period_do_not_count() {
    let mut server = Server::with_demo_options("health-start", &[]);
    let check = json!({
        "Test":["CMD-SHELL","test -e /ok"], "Interval":60_000*MS, "Timeout":5000*MS, "Retries":1,
        "StartPeriod":60_000*MS, "StartInterval":50*MS
    });
    create(&server, "boot", check, "sleep 1; touch /ok; exec sleep 60");
    server.call("POST", "/containers/boot/start", 204);
    let health = until(&server, "boot", |h| {
        h["Log"].as_array().is_some_and(|log| log.len() >= 3)
    });
    assert_eq!(
        (&health["Status"], &health["FailingStreak"]),
        (&json!("starting"), &json!(0))
    );
    assert_eq!(listed(&server, "starting"), ["/boot"]);
    until(&server, "boot", status("healthy"));
    server.call("DELETE", "/containers/boot?force=1", 204);
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, BOLT_TEST_ROOTFS and Linux user namespaces"]
fn docker_cli_configures_and_reports_checks() {
    if env::var_os("BOLT_TEST_DOCKER_CLI").is_none() {
        return;
    }
    let mut server = Server::with_demo_options("health-cli", &[]);
    let options = "run -d --name web --network none --pull never --health-interval 100ms \
        --health-timeout 5s --health-retries 1 --health-start-period 1ms --health-start-interval 50ms";
    let mut args: Vec<_> = options.split_whitespace().collect();
    args.extend(["--health-cmd", "test -e /ok", "demo", "sleep", "60"]);
    docker(&server, &args);
    until(&server, "web", status("unhealthy"));
    docker(&server, &["exec", "web", "touch", "/ok"]);
    until(&server, "web", status("healthy"));
    let shown = docker(
        &server,
        &[
            "ps",
            "--filter",
            "health=healthy",
            "--format",
            "{{.Names}} {{.Status}}",
        ],
    );
    assert!(
        shown.starts_with("web Up ") && shown.ends_with(" (healthy)\n"),
        "{shown}"
    );
    let events = docker(
        &server,
        &[
            "events",
            "--since",
            "1",
            // Docker rounds the time down to a whole second.
            "--until",
            "-1s",
            "--filter",
            "event=health_status",
            "--format",
            "{{.Action}}",
        ],
    );
    assert_eq!(events, "health_status: unhealthy\nhealth_status: healthy\n");
    let args = [
        "create",
        "--name",
        "off",
        "--network",
        "none",
        "--no-healthcheck",
        "demo",
        "true",
    ];
    docker(&server, &args);
    assert_eq!(
        docker(
            &server,
            &[
                "inspect",
                "-f",
                "{{json .Config.Healthcheck}} {{json .State.Health}}",
                "off"
            ]
        ),
        "{\"Test\":[\"NONE\"]} null\n"
    );
    docker(&server, &["rm", "-f", "web", "off"]);
    server.shutdown();
}

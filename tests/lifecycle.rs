//! Run with a native Alpine BOLT_TEST_ROOTFS and --include-ignored on Linux.
use std::{
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::Command,
    thread,
    time::{Duration, Instant},
};

struct Store(PathBuf);

impl Store {
    fn new(case: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-lifecycle-{case}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn fixture(case: &str) -> Self {
        let s = Self::new(case);
        s.call(
            &["import", "demo", &env::var("BOLT_TEST_ROOTFS").unwrap()],
            0,
        );
        s
    }

    fn project(&self, yaml: &str) {
        fs::write(self.0.join("compose.yaml"), yaml).unwrap();
    }

    fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bolt"));
        cmd.current_dir(&self.0)
            .env("BOLT_HOME", self.0.join("store"));
        cmd
    }

    fn call(&self, args: &[&str], code: i32) -> String {
        let out = self.cli().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn wait_for(&self, args: &[&str], text: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let out = self.call(args, 0);
            if out.contains(text) {
                return out;
            }
            assert!(
                Instant::now() < deadline,
                "{args:?}: expected {text:?}, got {out:?}"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if self.0.join("compose.yaml").is_file() {
            let _ = self.cli().args(["compose", "down"]).output();
        } else {
            let _ = self.cli().args(["stop", "app"]).output();
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn invalid_log_tail_is_rejected_before_connecting() {
    let s = Store::new("bad-tail");
    s.project("services: {}");
    for args in [
        &["logs", "--tail", "-1", "app"][..],
        &["logs", "--tail=262145", "app"],
        &["compose", "logs", "--tail", "+1"],
        &["compose", "logs", "--tail="],
        &["compose", "logs", "--tail"],
    ] {
        let out = s.cli().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(125));
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("expected --tail"));
    }
}

#[test]
fn standalone_metadata_and_guarded_actions_fail_closed_with_older_supervisors() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
    };
    let s = Store::new("legacy");
    assert_eq!(s.call(&["ps", "--json"], 0), "[]\n");
    assert_eq!(s.call(&["ps"], 0), "NAME\tPID\tSTATUS\n");
    for args in [
        &["ps", "--json", "--json"][..],
        &["logs", "--id", "abc", "app"],
        &["stop", "--id", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:", "app"],
    ] {
        assert!(s.call(args, 125).is_empty());
    }

    let path = s.0.join("store/services/run-app");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)
        .unwrap();
    let socket = UnixListener::bind(path.join("control.sock")).unwrap();
    let id = "a".repeat(32);
    let expected = [
        "inspect-job :json".to_owned(),
        format!("logs-id {id}:"),
        format!("logs-id {id}:tail=0"),
        "logs-tail app:tail=1".to_owned(),
        format!("stop-id {id}:timeout=10"),
    ];
    let legacy = thread::spawn(move || {
        for header in expected {
            let (mut peer, _) = socket.accept().unwrap();
            let mut input = String::new();
            peer.read_to_string(&mut input).unwrap();
            assert_eq!(input, header);
            // An older supervisor rejects the colon in the service selector.
            peer.write_all(b"\x01unknown or pending service").unwrap();
        }
        // An unguarded fallback would send a second request here.
        for (header, reply) in [
            ("list ", "\0app\t123\trunning\n"),
            ("logs app", "\0legacy output\n"),
        ] {
            let (mut peer, _) = socket.accept().unwrap();
            let mut input = String::new();
            peer.read_to_string(&mut input).unwrap();
            assert_eq!(input, header);
            peer.write_all(reply.as_bytes()).unwrap();
        }
    });
    assert!(s.call(&["ps", "--json"], 125).is_empty());
    assert!(s.call(&["logs", "--id", &id, "app"], 125).is_empty());
    assert!(s
        .call(&["logs", "--tail=0", "--id", &id, "app"], 125)
        .is_empty());
    assert!(s.call(&["logs", "--tail", "1", "app"], 125).is_empty());
    assert!(s.call(&["stop", "--id", &id, "app"], 125).is_empty());
    assert!(s.call(&["ps"], 0).contains("app\t123\trunning\n"));
    assert_eq!(s.call(&["logs", "app"], 0), "legacy output\n");
    legacy.join().unwrap();
}

#[test]
#[ignore = "requires Linux namespaces, mount_setattr and BOLT_TEST_ROOTFS"]
fn standalone_id_survives_retries_and_protects_a_reused_name() {
    use serde_json::{json, Value};
    use std::time::{SystemTime, UNIX_EPOCH};
    let s = Store::fixture("identity");
    let inspect = || {
        let output = s.call(&["ps", "--json"], 0);
        assert!(!output.contains("private-marker"));
        let mut rows: Vec<Value> = serde_json::from_str(&output).unwrap();
        assert_eq!(rows.len(), 1);
        rows.pop().unwrap()
    };
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let before = now();
    s.call(
        &[
            "run",
            "-d",
            "--name",
            "app",
            "--restart=on-failure:1",
            "--health-cmd",
            "true",
            "--health-interval=50ms",
            "--read-only",
            "-e",
            "TOKEN=private-marker",
            "-v",
            "private-marker:/tmp",
            "-p",
            "8080",
            "demo",
            "sh",
            "-ec",
            r#"if [ ! -e /tmp/retry ]; then
                 echo first-private-marker
                 until test -e /tmp/retry; do sleep .05; done
                 exit 23
               fi
               echo recovered
               exec sleep 60"#,
        ],
        0,
    );
    s.wait_for(&["ps"], "running (healthy)");
    let first = inspect();
    let id = first["id"].as_str().unwrap();
    assert!(
        id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    assert_eq!(first["name"], "app");
    assert_eq!(first["image"], "demo");
    assert_eq!(first["status"], "running");
    assert_eq!(first["health"], "healthy");
    assert_eq!(first["restarts"], 0);
    assert_eq!(first["restart_policy"], "on-failure:1");
    assert_eq!(first["mount_count"], 1);
    s.call(&["update", "--restart", "no", "app"], 125);
    s.call(
        &["update", "--id", id, "--restart", "on-failure:0", "app"],
        125,
    );
    s.call(&["update", "--restart", "always", "--id", id, "app"], 0);
    let changed = inspect();
    assert_eq!(changed["restart_policy"], "always");
    assert_eq!(changed["pid"], first["pid"]);
    assert_eq!(changed["id"], first["id"]);
    s.call(
        &["update", "--id", id, "--restart", "on-failure:2", "app"],
        0,
    );
    assert_eq!(inspect()["restart_policy"], "on-failure:2");
    assert!(first["pid"].as_u64().unwrap() > 0);
    assert!(first["exit_code"].is_null());
    assert!((before..=now()).contains(&first["started_at"].as_u64().unwrap()));
    assert_eq!(first["network"], "loopback");
    assert_eq!(first["read_only"], true);
    assert_eq!(
        first["ports"],
        json!([s.call(&["port", "app"], 0).trim_end()])
    );
    fs::write(s.0.join("store/volumes/private-marker/retry"), "go").unwrap();
    s.wait_for(&["ps"], "running (healthy) [restarts=1]");
    let retried = inspect();
    assert_eq!(retried["id"], id);
    assert_eq!(retried["started_at"], first["started_at"]);
    assert_eq!(retried["restarts"], 1);
    assert_eq!(
        s.wait_for(&["logs", "--id", id, "app"], "recovered"),
        "first-private-marker\nrecovered\n"
    );
    assert_eq!(
        s.call(&["logs", "--id", id, "--tail", "1", "app"], 0),
        "recovered\n"
    );
    assert!(s.call(&["logs", "--tail=0", "app"], 0).is_empty());
    s.call(&["stop", "-t", "0", "--id", id, "app"], 0);
    assert_eq!(s.call(&["ps", "--json"], 0), "[]\n");

    s.call(
        &[
            "run",
            "-d",
            "--name",
            "app",
            "demo",
            "sh",
            "-ec",
            "echo replacement; exec sleep 60",
        ],
        0,
    );
    let replacement = inspect();
    let new_id = replacement["id"].as_str().unwrap();
    assert_ne!(new_id, id);
    assert_eq!(replacement["network"], "none");
    assert_eq!(replacement["ports"], json!([]));
    assert!(replacement["health"].is_null());
    assert!(s.call(&["logs", "--id", id, "app"], 125).is_empty());
    for limit in ["0", "1"] {
        assert!(s
            .call(&["logs", "--tail", limit, "--id", id, "app"], 125)
            .is_empty());
    }
    assert!(s.call(&["stop", "--id", id, "app"], 125).is_empty());
    assert_eq!(
        s.wait_for(&["logs", "--id", new_id, "app"], "replacement"),
        "replacement\n"
    );
    s.call(&["update", "--id", id, "--restart", "always", "app"], 125);
    assert_eq!(inspect()["restart_policy"], "no");
    s.call(&["stop", "--id", new_id, "-t", "0", "app"], 0);
}

const GATED: &str = r#"
volumes:
  shared: {}
services:
  db:
    image: demo
    environment: {TOKEN: inside}
    volumes: ["shared:/state"]
    command: [sleep, "60"]
    healthcheck:
      test:
        - CMD-SHELL
        - |
          test "$$TOKEN" = inside || exit 2
          if [ ! -f /tmp/tried ]; then touch /tmp/tried; exit 1; fi
          touch /state/probed
      interval: 50ms
      timeout: 2s
      retries: 3
  client:
    image: demo
    volumes: ["shared:/state:ro"]
    depends_on:
      db: {condition: service_healthy}
    command: [sh, -ec, 'test -f /state/probed || exit 32; touch /tmp/started; exec sleep 60']
    healthcheck:
      test: [CMD, /bin/sh, -ec, "test -f /tmp/started"]
      interval: 50ms
"#;

#[test]
fn validate_health_dependencies_and_policies_without_images() {
    let s = Store::new("config");
    s.project(GATED);
    let normalized = s.call(&["compose", "config"], 0);
    s.project(&normalized);
    assert_eq!(
        s.call(&["compose", "config", "--services"], 0),
        "db\nclient\n"
    );
    let gate = |settings: &str| {
        s.project(&format!(
            "services:\n  db:\n    image: demo\n    {settings}\n  client:\n    image: demo\n    depends_on: {{db: {{condition: service_healthy}}}}"
        ));
    };
    gate("healthcheck: {test: [CMD, /bin/true], timeout: forever}");
    s.call(&["compose", "config"], 125);
    // As in Docker Compose, config accepts these and up refuses them.
    for settings in [
        "healthcheck: {disable: true}",
        "healthcheck: {test: [NONE]}",
        "healthcheck: {test: [CMD]}",
    ] {
        gate(settings);
        s.call(&["compose", "config"], 0);
        s.call(&["compose", "up"], 125);
    }
    for policy in ["sometimes", "always:2", "on-failure:-1", "on-failure:"] {
        s.project(&format!(
            "services: {{db: {{image: demo, restart: '{policy}'}}}}"
        ));
        s.call(&["compose", "config"], 0);
        s.call(&["compose", "up"], 125);
    }
    assert!(!s.0.join("store").exists());
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn compose_logs_tail_is_per_service_and_preserves_partial_lines() {
    let s = Store::fixture("compose-tail");
    s.project(
        r#"
services:
  db:
    image: demo
    command: ["sh", "-ec", "echo first; echo ready; exec sleep 60"]
  worker:
    image: demo
    command: ["sh", "-ec", "echo second; printf working; exec sleep 60"]
"#,
    );
    s.call(&["compose", "up", "-d"], 0);
    s.wait_for(&["compose", "logs", "db"], "ready");
    s.wait_for(&["compose", "logs", "worker"], "working");
    assert_eq!(
        s.call(&["compose", "logs", "--tail", "1"], 0),
        "== db ==\nready\n== worker ==\nworking\n"
    );
    assert_eq!(
        s.call(&["compose", "logs", "--tail=1", "worker"], 0),
        "working"
    );
    assert!(s.call(&["compose", "logs", "--tail", "0"], 0).is_empty());
    assert!(s
        .call(&["compose", "logs", "--tail", "0", "missing"], 125)
        .is_empty());
    s.call(&["compose", "down", "-t", "0"], 0);
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn wait_requires_health_and_gates_the_dependent_before_its_first_instruction() {
    let s = Store::fixture("gated");
    s.project(GATED);
    s.call(&["compose", "up", "--wait", "--wait-timeout", "10"], 0);
    let ps = s.call(&["compose", "ps"], 0);
    assert_eq!(ps.matches("running (healthy)").count(), 2, "{ps}");
    s.call(&["compose", "down"], 0);
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn failed_wait_releases_the_project_for_an_immediate_retry() {
    let s = Store::fixture("wait");
    let yaml = r#"
services:
  app:
    image: demo
    command: [sleep, "60"]
    healthcheck:
      test: "exit 3"
      retries: 1
      interval: 50ms
"#;
    for test in ["exit 3", "sleep 30"] {
        s.project(&yaml.replace("exit 3", test));
        s.call(&["compose", "up", "--wait", "--wait-timeout", "2"], 125);
        s.call(&["compose", "ps"], 125);
    }
    s.project(&yaml.replace("exit 3", "exit 0"));
    s.call(&["compose", "up", "--wait", "--wait-timeout", "5"], 0);
    s.call(&["compose", "down"], 0);
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn timed_out_probe_can_recover_without_restarting_the_service_or_leaking_output() {
    let s = Store::fixture("probe");
    s.call(
        &[
            "run",
            "-d",
            "--name",
            "app",
            "--restart=on-failure:2",
            "--health-cmd",
            "echo probe; test -f /tmp/pass || exec sleep 30",
            "--health-interval=50ms",
            "--health-timeout",
            "150ms",
            "--health-retries",
            "1",
            "demo",
            "sh",
            "-ec",
            "echo service; exec sleep 60",
        ],
        0,
    );
    let before = s.wait_for(&["ps"], "running (unhealthy)");
    s.call(&["exec", "app", "touch", "/tmp/pass"], 0);
    let after = s.wait_for(&["ps"], "running (healthy)");
    let pid = |out: &str| -> u32 {
        out.lines()
            .find_map(|line| line.strip_prefix("app\t"))
            .unwrap()
            .split('\t')
            .next()
            .unwrap()
            .parse()
            .unwrap()
    };
    assert_eq!(pid(&before), pid(&after));
    assert_eq!(s.call(&["logs", "app"], 0), "service\n");
    s.call(&["stop", "app"], 0);
}

#[test]
#[ignore = "requires rootless bridge support and BOLT_TEST_ROOTFS"]
fn restart_rebuilds_scratch_and_keeps_the_volume_network_and_logs() {
    let s = Store::fixture("restart");
    s.project(
        r#"
volumes:
  state: {}
services:
  peer:
    image: demo
    network_mode: bridge
    volumes: ["state:/state"]
    command: [sleep, "60"]
  app:
    image: demo
    network_mode: bridge
    restart: "on-failure:2"
    volumes: ["state:/state"]
    command:
      - sh
      - -ec
      - |
        if [ ! -f /state/once ]; then
          touch /state/once /tmp/leftover
          stage=first
        else
          test ! -e /tmp/leftover
          stage=recovered
        fi
        echo "$$stage"
        while true; do
          printf 'HTTP/1.0 200 OK\r\n\r\n%s\n' "$$stage" | nc -l -p 8080 >/dev/null
        done &
        touch /tmp/ready
        if [ "$$stage" = first ]; then
          until test -e /state/exit; do sleep .05; done
          exit 42
        fi
        exec sleep 60
    healthcheck:
      test: "test -f /tmp/ready"
      interval: 50ms
"#,
    );
    s.call(&["compose", "up", "--wait", "--wait-timeout", "10"], 0);
    // Keep the same peer's neighbor cache warm across the replacement.
    let fetch = || {
        let cmd = "for i in 1 2 3 4 5; do wget -T 1 -qO- http://app:8080/ && exit 0; sleep .1; done; exit 1";
        s.call(&["compose", "exec", "-T", "peer", "sh", "-c", cmd], 0)
    };
    assert_eq!(fetch(), "first\n");
    s.call(
        &["compose", "exec", "-T", "peer", "touch", "/state/exit"],
        0,
    );
    let logs = s.wait_for(&["compose", "logs", "app"], "recovered\n");
    assert_eq!(logs, "first\nrecovered\n");
    assert_eq!(fetch(), "recovered\n");
    s.call(&["compose", "down"], 0);
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn retry_budget_counts_restarts_after_the_initial_launch() {
    let s = Store::fixture("exhausted");
    s.project(
        r#"
services:
  task:
    image: demo
    restart: "on-failure:2"
    command: [sh, -ec, 'echo attempt; exit 23']
"#,
    );
    assert_eq!(
        s.call(&["compose", "up"], 23),
        "attempt\nattempt\nattempt\n"
    );
    s.call(&["compose", "ps"], 125);
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn explicit_stop_during_backoff_prevents_further_restarts() {
    let s = Store::fixture("stop");
    s.call(
        &[
            "run",
            "-d",
            "--name",
            "app",
            "--restart",
            "always",
            "-v",
            "state:/state",
            "-v",
            "empty:/data",
            "demo",
            "sh",
            "-ec",
            "echo run; while [ ! -e /state/exit ]; do sleep .05; done",
        ],
        0,
    );
    s.call(&["exec", "app", "touch", "/state/exit"], 0);
    s.wait_for(&["logs", "app"], "run\nrun\n");
    s.wait_for(&["ps"], "restarting");
    // The empty volume can only be busy because of its service lease.
    s.call(&["volume", "rm", "empty"], 125);
    s.call(&["stop", "app"], 0);
    assert!(!s.call(&["ps"], 0).contains("app\t"));
    s.call(&["volume", "rm", "empty"], 0);
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn stop_drains_the_final_output_and_preserves_a_term_handlers_volume_write() {
    let s = Store::fixture("grace");
    s.call(
        &[
            "run",
            "-d",
            "--name",
            "app",
            "--restart=always",
            "-v",
            "state:/state",
            "demo",
            "sh",
            "-ec",
            // Write more than the pipe and retained log capacities before
            // flushing application state. Waiting without draining deadlocks.
            r#"trap 'dd if=/dev/zero bs=16384 count=64; echo saved >>/state/done; exit 0' TERM
               echo ready
               while :; do sleep .05; done"#,
        ],
        0,
    );
    s.wait_for(&["logs", "app"], "ready");
    for args in [
        &["stop", "-t", "-1", "app"][..],
        &["stop", "--timeout=601", "app"],
        &["stop", "-t", "1", "--timeout=3", "app"],
    ] {
        s.call(args, 125);
    }
    s.call(&["stop", "--timeout=5", "app"], 0);
    assert!(!s.call(&["ps"], 0).contains("app\t"));
    assert_eq!(
        s.call(
            &["run", "-v", "state:/state:ro", "demo", "cat", "/state/done"],
            0
        ),
        "saved\n"
    );
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn services_have_ten_seconds_to_save_their_state() {
    let s = Store::fixture("patience");
    let script = "trap 'sleep 2; echo saved >>/state/done; exit 0' TERM; echo ready; while :; do sleep .05; done";
    s.call(
        &[
            "run",
            "-d",
            "--name",
            "app",
            "-v",
            "state:/state",
            "demo",
            "sh",
            "-c",
            script,
        ],
        0,
    );
    s.wait_for(&["logs", "app"], "ready");
    s.call(&["stop", "app"], 0);
    let read = ["run", "-v", "state:/state:ro", "demo", "cat", "/state/done"];
    assert_eq!(s.call(&read, 0), "saved\n");
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn stop_deadline_forces_a_service_which_ignores_term() {
    let s = Store::fixture("deadline");
    s.call(
        &[
            "run",
            "-d",
            "--name",
            "app",
            "demo",
            "sh",
            "-ec",
            "trap '' TERM; echo ready; exec sleep 60",
        ],
        0,
    );
    s.wait_for(&["logs", "app"], "ready");
    let start = Instant::now();
    s.call(&["stop", "-t", "1", "app"], 0);
    assert!(start.elapsed() >= Duration::from_secs(1));
    assert!(start.elapsed() < Duration::from_secs(8));
    assert!(!s.call(&["ps"], 0).contains("app\t"));
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn stop_keeps_controls_responsive_and_a_second_stop_can_force_cleanup() {
    let s = Store::fixture("shorten");
    s.call(
        &[
            "run",
            "-d",
            "--name",
            "app",
            "-v",
            "state:/state",
            "demo",
            "sh",
            "-ec",
            "trap 'echo stopping' TERM; echo ready; while :; do sleep .05; done",
        ],
        0,
    );
    s.wait_for(&["logs", "app"], "ready");
    let mut first = s
        .cli()
        .args(["stop", "--timeout", "30", "app"])
        .spawn()
        .unwrap();
    s.wait_for(&["logs", "app"], "stopping");
    assert!(s.call(&["ps"], 0).contains("\tstopping"));
    s.call(&["exec", "app", "true"], 125);
    s.call(&["volume", "rm", "state"], 125);
    let start = Instant::now();
    s.call(&["stop", "-t", "0", "app"], 0);
    assert!(first.wait().unwrap().success());
    assert!(start.elapsed() < Duration::from_secs(8));
    s.call(&["volume", "rm", "state"], 0);
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn compose_down_uses_startup_grace_per_service_unless_overridden() {
    let s = Store::fixture("per-service-grace");
    let state = s.0.join("state");
    fs::create_dir(&state).unwrap();
    let project = r#"
services:
  short:
    image: demo
    volumes: ['./state:/state']
    stop_grace_period: 250ms
    command:
      - sh
      - -ec
      - |
        trap 'sleep 1; touch /state/short; exit 0' TERM
        echo ready
        while :; do sleep .05; done
  long:
    image: demo
    volumes: ['./state:/state']
    stop_grace_period: 5s
    command:
      - sh
      - -ec
      - |
        trap 'sleep 1; touch /state/long; exit 0' TERM
        echo ready
        while :; do sleep .05; done
"#;
    for (args, short, long) in [
        (&["compose", "down"][..], false, true),
        (&["compose", "down", "--timeout=5"], true, true),
        (&["compose", "down", "-t", "0"], false, false),
    ] {
        s.project(project);
        s.call(&["compose", "up", "-d"], 0);
        for name in ["short", "long"] {
            s.wait_for(&["compose", "logs", name], "ready");
        }
        // Changing the file must not change the live supervisor's policy.
        s.project(&project.replace("250ms", "5s"));
        s.call(args, 0);
        for (name, expected) in [("short", short), ("long", long)] {
            let marker = state.join(name);
            assert_eq!(marker.exists(), expected, "{args:?} {name}");
            if expected {
                fs::remove_file(marker).unwrap();
            }
        }
    }
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn compose_down_signals_the_entire_project_before_waiting() {
    let s = Store::fixture("down");
    // Each service can finish only after the other receives SIGTERM.
    s.project(
        r#"
volumes:
  state: {}
services:
  a:
    image: demo
    volumes: ['state:/state']
    command:
      - sh
      - -ec
      - |
        trap 'touch /state/a; until test -f /state/b; do sleep .05; done; echo a >/state/a.done; exit 0' TERM
        echo ready
        while :; do sleep .05; done
  b:
    image: demo
    volumes: ['state:/state']
    command:
      - sh
      - -ec
      - |
        trap 'touch /state/b; until test -f /state/a; do sleep .05; done; echo b >/state/b.done; exit 0' TERM
        echo ready
        while :; do sleep .05; done
"#,
    );
    s.call(&["compose", "up", "-d"], 0);
    for name in ["a", "b"] {
        s.wait_for(&["compose", "logs", name], "ready");
    }
    s.call(&["compose", "down", "-t", "1", "--timeout=3"], 125);
    s.call(&["compose", "down", "--timeout", "5"], 0);
    let volumes = s.call(&["volume", "ls"], 0);
    let state = volumes
        .split_whitespace()
        .find(|s| s.ends_with("state"))
        .unwrap();
    assert_eq!(
        s.call(
            &[
                "run",
                "-v",
                &format!("{state}:/state:ro"),
                "demo",
                "cat",
                "/state/a.done",
                "/state/b.done"
            ],
            0,
        ),
        "a\nb\n"
    );
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn shell_probes_reap_descendants_even_when_pid_one_does_not() {
    let s = Store::fixture("reaper");
    // sleep never waits for adopted children. A timed-out shell and a
    // successful shell both leave a long-running child for Bolt to clean up.
    s.call(
        &[
            "run",
            "-d",
            "--name",
            "app",
            "--health-cmd",
            "sleep 30 & if [ ! -f /tmp/pass ]; then wait; fi; exit 0",
            "--health-interval",
            "50ms",
            "--health-timeout",
            "200ms",
            "--health-retries",
            "2",
            "demo",
            "sleep",
            "60",
        ],
        0,
    );
    s.wait_for(&["ps"], "running (unhealthy)");
    s.call(&["exec", "app", "touch", "/tmp/pass"], 0);
    s.wait_for(&["ps"], "running (healthy)");
    // Exec helpers have a parent outside the service PID namespace. Only
    // an escaped or unreaped probe descendant would have PPID 1 here.
    let orphans = s.call(
        &[
            "exec",
            "app",
            "sh",
            "-c",
            r#"for f in /proc/[0-9]*/stat; do
                   if read -r pid name state ppid rest < "$f" && [ "$ppid" = 1 ]; then
                       echo "$pid $name $state"
                   fi
               done"#,
        ],
        0,
    );
    assert!(
        orphans.is_empty(),
        "probe descendants under PID 1: {orphans}"
    );
    s.call(&["stop", "app"], 0);
}

/// Tag the demo image again with a health check and a stop signal.
fn declare(s: &Store) {
    let tags = s.0.join("store/tags");
    let root = fs::read_to_string(tags.join("demo")).unwrap();
    let record = format!(
        r#"{{"version":1,"rootfs":"{}","config":{{"Entrypoint":[],"Cmd":[],"Env":[],"WorkingDir":"","User":"","Metadata":{{"StopSignal":"SIGUSR1","Healthcheck":{{"Test":["CMD","test","-e","/tmp/ok"],"Interval":50000000}}}}}}}}"#,
        root.trim()
    );
    fs::write(tags.join("declared"), record).unwrap();
}

const TRAPS: &str =
    "trap 'echo usr1 >>/state/by; exit' USR1; trap 'echo term >>/state/by; exit' TERM; \
    touch /tmp/ok; echo ready; while :; do sleep .05; done";

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn compose_exit_code_from_gracefully_stops_siblings_only_on_success() {
    let s = Store::fixture("exit-grace");
    declare(&s);
    let state = s.0.join("state");
    fs::create_dir(&state).unwrap();
    // The image check waits until the shell has installed both traps.
    for (code, grace, saved) in [(0, "3s", true), (0, "0s", false), (23, "3s", false)] {
        s.project(&format!(
            r#"
services:
  db:
    image: declared
    volumes: ['./state:/state']
    stop_grace_period: {grace}
    command: [sh, -c, "{TRAPS}"]
  worker:
    image: demo
    depends_on:
      db: {{condition: service_healthy}}
    command: [sh, -c, "exit {code}"]
"#
        ));
        s.call(&["compose", "up", "--exit-code-from", "worker"], code);
        let marker = state.join("by");
        assert_eq!(marker.exists(), saved, "code={code} grace={grace}");
        if saved {
            assert_eq!(fs::read_to_string(&marker).unwrap(), "usr1\n");
            fs::remove_file(marker).unwrap();
        }
    }
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn services_use_the_check_and_the_stop_signal_of_their_image() {
    let s = Store::fixture("declared");
    declare(&s);
    let run = |options: &[&str]| {
        let start = ["run", "-d", "--name", "app", "-v", "state:/state"];
        let command = ["declared", "sh", "-c", TRAPS];
        s.call(&[&start, options, &command].concat(), 0);
        s.wait_for(&["logs", "app"], "ready");
    };
    run(&[]);
    s.wait_for(&["ps"], "running (healthy)");
    s.call(&["stop", "-t", "10", "app"], 0);
    run(&["--no-healthcheck", "--stop-signal", "TERM"]);
    assert!(!s.call(&["ps"], 0).contains("(healthy)"));
    s.call(&["stop", "-t", "10", "app"], 0);
    // One option replaces one value of the image.
    run(&["--health-cmd", "false", "--health-retries=1"]);
    s.wait_for(&["ps"], "running (unhealthy)");
    s.call(&["stop", "-t", "10", "app"], 0);
    let by = ["run", "-v", "state:/state", "demo", "cat", "/state/by"];
    assert_eq!(s.call(&by, 0), "usr1\nterm\nusr1\n");
    // A job in the foreground has no supervisor and ignores both.
    s.call(&["run", "--no-healthcheck", "declared", "true"], 0);
    s.call(&["run", "--stop-signal=TERM", "declared", "true"], 125);
    s.call(
        &["run", "-d", "--stop-signal=NOPE", "declared", "true"],
        125,
    );
    s.call(&["run", "-d", "--health-retries=1", "demo", "true"], 125);
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn compose_services_wait_for_the_check_of_an_image() {
    let s = Store::fixture("declared-compose");
    declare(&s);
    let project = |image: &str, settings: &str| {
        s.project(&format!(
            "volumes: {{state: {{name: state}}}}\nservices:\n  db:\n    image: {image}\n    volumes: ['state:/state']\n    command: [sh, -c, \"{}\"]\n{settings}  app:\n    image: demo\n    command: [sleep, '60']\n    depends_on: {{db: {{condition: service_healthy}}}}\n",
            TRAPS
        ));
    };
    project("demo", "");
    s.call(&["compose", "up", "-d"], 125);
    project("declared", "");
    s.call(&["compose", "up", "--wait"], 0);
    let ps = s.call(&["compose", "ps"], 0);
    assert!(ps.contains("running (healthy)"), "{ps}");
    s.call(&["compose", "down", "-t", "10"], 0);
    project("declared", "    stop_signal: SIGTERM\n");
    s.call(&["compose", "up", "--wait"], 0);
    s.call(&["compose", "down", "-t", "10"], 0);
    let by = ["run", "-v", "state:/state", "demo", "cat", "/state/by"];
    assert_eq!(s.call(&by, 0), "usr1\nterm\n");
}

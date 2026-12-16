//! A live exec must join the supervised process, including its existing
//! writable layer, user mapping and resource budget. Use a native Alpine tar.
mod common;

use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(5);

struct Store(PathBuf);

impl Store {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-exec-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let s = Self(path);
        let archive = env::var("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
        s.call(&["import", "demo", &archive], 0);
        s
    }

    fn bolt(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bolt"));
        cmd.current_dir(&self.0)
            .env("BOLT_HOME", self.0.join("store"))
            .env("HOST_ONLY_SENTINEL", "private")
            .env_remove("BOLT_CGROUP_PARENT");
        cmd
    }

    fn call(&self, args: &[&str], code: i32) -> Output {
        let result = self.bolt().args(args).output().unwrap();
        assert_eq!(result.status.code(), Some(code), "{args:?}: {result:?}");
        result
    }

    fn start(&self) {
        self.call(&["run", "-d", "--name", "app", "demo", "sleep", "60"], 0);
        let socket = self.0.join("store/services/run-app/control.sock");
        assert_eq!(
            fs::metadata(socket).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if self.0.join("compose.yaml").exists() {
            let _ = self.bolt().args(["compose", "down"]).output();
        } else {
            let _ = self.bolt().args(["stop", "app"]).output();
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn eventually(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for service");
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn exec_joins_the_live_container_and_inherits_the_launch_configuration() {
    let s = Store::new("shared");
    let path = s.0.join("app.tar");
    common::archive(
        &path,
        serde_json::json!({
            "Entrypoint": ["/bin/sh", "-ec"],
            "Cmd": ["echo started > marker; echo ready; exec sleep 60"],
            "Env": ["MODE=image", "KEEP=a=b"],
            "WorkingDir": "/tmp"
        }),
    );
    s.call(
        &[
            "pull",
            &format!("docker-archive:{}", path.display()),
            "demo",
        ],
        0,
    );
    s.call(
        &[
            "run",
            "-d",
            "--name",
            "app",
            "--hostname",
            "inside",
            "-e",
            "MODE=job",
            "demo",
        ],
        0,
    );
    eventually(|| s.call(&["logs", "app"], 0).stdout == b"ready\n");

    // Refresh the tag while PID 1 is running. Exec must use the live settings.
    let archive = env::var("BOLT_TEST_ROOTFS").unwrap();
    s.call(&["import", "demo", &archive], 0);
    let check = r#"
        test "$$" -gt 1
        for ns in user mnt pid net ipc uts; do
            ours=$(readlink /proc/self/ns/$ns)
            theirs=$(readlink /proc/1/ns/$ns)
            test "$ours" = "$theirs"
        done
        test "$(id -u):$(id -g)" = 0:0
        test "$(hostname):$HOSTNAME" = inside:inside
        test "$MODE:$KEEP:$PWD" = job:a=b:/tmp
        test -z "${HOST_ONLY_SENTINEL+x}${BOLT_HOME+x}"
        expected=1
        # Setuid programs need several identities. Otherwise they stay off.
        if test "$(grep -c . /proc/self/uid_map)" -gt 1; then expected=0; fi
        grep -q "^NoNewPrivs:[[:space:]]*$expected\$" /proc/self/status
        # Root keeps Docker's default capabilities, limited to this namespace.
        for cap in Eff Prm Bnd; do
            grep -q "^Cap$cap:[[:space:]]*00000000a80425fb$" /proc/self/status
        done
        for cap in Inh Amb; do
            grep -q "^Cap$cap:[[:space:]]*0000000000000000$" /proc/self/status
        done
        test "$(cat marker)" = started
        printf '%s\n' "$@" > marker
    "#;
    s.call(
        &[
            "exec", "app", "sh", "-ec", check, "_", "--env", "$HOME", "a b", "",
        ],
        0,
    );
    let out = s.call(
        &[
            "exec",
            "-w",
            "/",
            "--env",
            "MODE=exec",
            "-e",
            "KEEP=",
            "app",
            "sh",
            "-ec",
            r#"echo "$MODE:$KEEP:$PWD"; cat /tmp/marker"#,
        ],
        0,
    );
    assert_eq!(out.stdout, b"exec::/\n--env\n$HOME\na b\n\n");
    let unchanged = s.call(
        &["exec", "app", "sh", "-ec", r#"echo "$MODE:$KEEP:$PWD""#],
        0,
    );
    assert_eq!(unchanged.stdout, b"job:a=b:/tmp\n");
    assert_eq!(s.call(&["logs", "app"], 0).stdout, b"ready\n");
}

#[test]
#[ignore = "requires rootless Linux namespaces and BOLT_TEST_ROOTFS"]
fn exec_streams_binary_input_and_separate_untruncated_output() {
    let s = Store::new("pipes");
    s.start();
    // Supply actual stdin even in the default case. It must stay disconnected.
    let file = s.0.join("input");
    fs::write(&file, b"host input").unwrap();
    let result = s
        .bolt()
        .args(["exec", "app", "cat"])
        .stdin(fs::File::open(file).unwrap())
        .output()
        .unwrap();
    assert!(
        result.status.success() && result.stdout.is_empty(),
        "{result:?}"
    );

    let script = r#"
        cat
        head -c 524288 /dev/zero
        echo diagnostic >&2
        head -c 524288 /dev/zero >&2
        exit 23
    "#;
    let mut client = s
        .bolt()
        .args(["exec", "-i", "app", "sh", "-ec", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let data = b"hello\0\xff\n";
    client.stdin.take().unwrap().write_all(data).unwrap();
    let out = client.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(23));
    for (stream, prefix) in [
        (&out.stdout, &data[..]),
        (&out.stderr, &b"diagnostic\n"[..]),
    ] {
        assert_eq!(stream.len(), prefix.len() + 524288);
        assert!(stream.starts_with(prefix));
        assert!(stream[prefix.len()..].iter().all(|&b| b == 0));
    }
    assert!(s.call(&["logs", "app"], 0).stdout.is_empty());
}

#[test]
#[ignore = "requires rootless Linux namespaces and BOLT_TEST_ROOTFS"]
fn invalid_exec_and_payload_failures_leave_the_service_alive() {
    let s = Store::new("invalid");
    s.start();
    for args in [
        &["exec", "app"][..],
        &["exec", "app", ""],
        &["exec", "unknown", "true"],
        &["exec", "../run-app", "true"],
        &["exec", "-it", "app", "true"],
        &["exec", "--privileged=maybe", "app", "true"],
        &["exec", "-e", "HOST_ONLY_SENTINEL", "app", "true"],
        &["exec", "--workdir", "relative", "app", "true"],
        &["exec", "-w", "/missing", "app", "true"],
    ] {
        s.call(args, 125);
    }
    s.call(&["exec", "app", "/etc/alpine-release"], 126);
    s.call(&["exec", "app", "/missing-program"], 127);
    s.call(&["exec", "app", "sh", "-c", "kill -TERM $$"], 143);
    s.call(&["exec", "app", "true"], 0);
    s.call(&["stop", "app"], 0);
    s.call(&["exec", "app", "true"], 125);
}

#[test]
#[ignore = "requires Linux namespaces, directory mounts and BOLT_TEST_ROOTFS"]
fn compose_exec_respects_service_selection_network_and_read_only_mounts() {
    let s = Store::new("compose");
    fs::write(
        s.0.join("compose.yaml"),
        r#"
services:
  init:
    image: demo
    command: ["/bin/true"]
  web:
    image: demo
    read_only: true
    network_mode: loopback
    working_dir: /tmp
    environment: {MODE: compose}
    volumes: ["data:/tmp"]
    command: [sleep, "60"]
    depends_on:
      init:
        condition: service_completed_successfully
volumes:
  data: {name: shared}
"#,
    )
    .unwrap();
    s.call(&["compose", "up", "-d"], 0);
    for name in ["init", "absent"] {
        s.call(&["compose", "exec", name, "true"], 125);
    }
    let out = s.call(
        &[
            "compose",
            "-f",
            "compose.yaml",
            "exec",
            "-T",
            "-e",
            "X=value",
            "web",
            "sh",
            "-ec",
            r#"
        test "$MODE:$X:$PWD" = compose:value:/tmp
        ip link show lo | grep -q UP
        test "$(readlink /proc/self/ns/net)" = "$(readlink /proc/1/ns/net)"
        if touch /etc/blocked 2>/dev/null; then exit 1; fi
        echo saved > result
        echo done
    "#,
        ],
        0,
    );
    assert_eq!(out.stdout, b"done\n");
    assert_eq!(
        s.call(
            &[
                "compose",
                "exec",
                "--workdir",
                "/",
                "web",
                "cat",
                "tmp/result"
            ],
            0
        )
        .stdout,
        b"saved\n"
    );
    s.call(&["compose", "down"], 0);
    s.call(&["compose", "exec", "web", "true"], 125);
    assert_eq!(
        fs::read(s.0.join("store/volumes/shared/result")).unwrap(),
        b"saved\n"
    );
}

/// One supervisor serves all services of a project. A command or health check
/// for a container that divides its cgroup must not hold up another service.
/// Release builds cannot keep a command in that state.
#[cfg(debug_assertions)]
#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn a_delayed_exec_holds_up_no_other_service() {
    const SAMPLES: usize = 10;
    let s = Store::new("delayed");
    fs::write(
        s.0.join("compose.yaml"),
        r#"
services:
  dividing:
    image: demo
    privileged: true
    network_mode: none
    command: [sleep, "300"]
    healthcheck: {test: [CMD, "true"], interval: 20ms, retries: 1000}
  other:
    image: demo
    network_mode: none
    command: [sleep, "300"]
"#,
    )
    .unwrap();
    let held = s.0.join("held");
    let up = s
        .bolt()
        .env("BOLT_TEST_EXEC_BUSY", &held)
        .args(["compose", "up", "-d"])
        .output()
        .unwrap();
    assert!(up.status.success(), "{up:?}");
    let other = || {
        let began = Instant::now();
        s.call(&["compose", "exec", "-T", "other", "true"], 0);
        began.elapsed()
    };
    let median = |mut times: Vec<Duration>| {
        times.sort();
        times[times.len() / 2]
    };
    let free = median((0..SAMPLES).map(|_| other()).collect());
    let mut delayed = Vec::new();
    let mut finished = 0;
    let deadline = Instant::now() + 4 * TIMEOUT;
    while delayed.len() < SAMPLES || finished == 0 {
        assert!(Instant::now() < deadline, "the other service waited");
        fs::write(&held, "").unwrap();
        let mut waiting = s
            .bolt()
            .args(["compose", "exec", "-T", "dividing", "echo", "late"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        thread::sleep(Duration::from_millis(30));
        let took = other();
        // Count it only if the first command was still waiting afterwards.
        if waiting.try_wait().unwrap().is_none() {
            delayed.push(took);
        }
        fs::remove_file(&held).unwrap();
        finished += usize::from(waiting.wait_with_output().unwrap().stdout == b"late\n");
    }
    let delayed = median(delayed);
    println!("exec in another service: median {free:?} alone, {delayed:?} during a retry");
    assert!(
        delayed < free + Duration::from_millis(20),
        "{free:?} alone, {delayed:?} during a retry"
    );
    s.call(&["compose", "down"], 0);
}

// Read a readiness line before the command exits. A buffered-until-exit
// protocol must fail this test without blocking the test runner indefinitely.
fn live_exec(s: &Store) -> (Child, u32) {
    let mut child = s
        .bolt()
        .args(["exec", "app", "sh", "-ec", "echo $$; exec sleep 30"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (send, recv) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(&mut stdout).read_line(&mut line);
        let _ = send.send((line, stdout));
    });
    let (line, stdout) = recv
        .recv_timeout(TIMEOUT)
        .expect("no streaming output from exec");
    child.stdout = Some(stdout);
    let pid = line.trim().parse().expect("expected a PID");
    assert!(pid > 1);
    (child, pid)
}

#[test]
#[ignore = "requires rootless Linux namespaces and BOLT_TEST_ROOTFS"]
fn disconnect_cancels_only_the_exec_and_stop_remains_responsive() {
    let s = Store::new("cancel");
    s.start();
    let (mut client, pid) = live_exec(&s);
    client.kill().unwrap();
    client.wait().unwrap();
    let check = format!("if test -e /proc/{pid}; then echo live; fi");
    eventually(|| {
        s.call(&["exec", "app", "sh", "-ec", &check], 0)
            .stdout
            .is_empty()
    });

    let (mut client, _) = live_exec(&s);
    let ps = s.call(&["ps"], 0);
    assert!(String::from_utf8_lossy(&ps.stdout).contains("app\t"));
    s.call(&["exec", "app", "true"], 0);
    assert!(client.try_wait().unwrap().is_none());
    s.call(&["stop", "app"], 0);
    eventually(|| client.try_wait().unwrap().is_some());
    assert!(!client.wait().unwrap().success());
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and optional BOLT_TEST_CGROUP_PARENT"]
fn exec_uses_the_existing_delegated_cgroup() {
    let Some(parent) = env::var_os("BOLT_TEST_CGROUP_PARENT") else {
        return;
    };
    let s = Store::new("limits");
    let out = s
        .bolt()
        .env("BOLT_CGROUP_PARENT", &parent)
        .args([
            "run",
            "-d",
            "--name",
            "app",
            "--pids-limit",
            "8",
            "demo",
            "sleep",
            "60",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let out = s.call(
        &[
            "exec",
            "app",
            "sh",
            "-ec",
            "cmp /proc/1/cgroup /proc/self/cgroup; cat /proc/self/cgroup /sys/fs/cgroup/pids.max",
        ],
        0,
    );
    // The job and its commands see their leaf as the root of the hierarchy.
    assert_eq!(out.stdout, b"0::/\n8\n");
    s.call(&["stop", "app"], 0);
    let left = fs::read_dir(parent).unwrap().any(|entry| {
        let name = entry.unwrap().file_name().into_string().unwrap();
        name.starts_with("bolt-")
    });
    assert!(!left, "service cgroup still exists after shutdown");
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and optional BOLT_TEST_CGROUP_PARENT"]
fn exec_cannot_bypass_a_full_task_budget() {
    let Some(parent) = env::var_os("BOLT_TEST_CGROUP_PARENT") else {
        return;
    };
    let s = Store::new("budget");
    let out = s
        .bolt()
        .env("BOLT_CGROUP_PARENT", parent)
        .args([
            "run",
            "-d",
            "--name",
            "app",
            "--pids-limit",
            "1",
            "demo",
            "sleep",
            "60",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let result = s.call(&["exec", "app", "echo", "must not run"], 125);
    assert!(result.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("cannot start exec"),
        "{result:?}"
    );
    assert!(String::from_utf8_lossy(&s.call(&["ps"], 0).stdout).contains("app\t"));
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn cancel_stops_child_processes_but_leaves_the_service_active() {
    let s = Store::new("descendants");
    s.start();
    let mut client = s
        .bolt()
        .args([
            "exec",
            "app",
            "sh",
            "-ec",
            "sleep 30 & echo $! > /tmp/child; wait",
        ])
        .spawn()
        .unwrap();
    let mut child = String::new();
    eventually(|| {
        let out = s.call(
            &[
                "exec",
                "app",
                "sh",
                "-c",
                "if test -s /tmp/child; then cat /tmp/child; fi",
            ],
            0,
        );
        child = String::from_utf8(out.stdout).unwrap();
        !child.is_empty()
    });
    let pid = child.trim().parse::<u32>().unwrap();
    client.kill().unwrap();
    client.wait().unwrap();
    // A non-reaping PID 1 may keep the terminated grandchild as a zombie.
    let probe =
        format!("if test -f /proc/{pid}/stat; then cut -d ' ' -f3 /proc/{pid}/stat || :; fi");
    eventually(|| {
        let status = s.call(&["exec", "app", "sh", "-ec", &probe], 0).stdout;
        status.is_empty() || status == b"Z\n"
    });
    s.call(&["exec", "app", "true"], 0);
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn foreground_compose_exec_and_natural_service_exit() {
    let s = Store::new("foreground");
    fs::write(
        s.0.join("compose.yaml"),
        r#"
services:
  live:
    image: demo
    command: [sh, -ec, "while ! test -f /tmp/done; do sleep 0.05; done"]
"#,
    )
    .unwrap();
    let mut project = s
        .bolt()
        .args(["compose", "up", "--exit-code-from", "live"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    eventually(|| {
        s.bolt()
            .args(["compose", "exec", "live", "true"])
            .output()
            .unwrap()
            .status
            .success()
    });
    let mut attached = s
        .bolt()
        .args([
            "compose",
            "exec",
            "live",
            "sh",
            "-ec",
            "touch /tmp/done; exec sleep 30",
        ])
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    eventually(|| project.try_wait().unwrap().is_some());
    assert!(project.wait().unwrap().success());
    eventually(|| attached.try_wait().unwrap().is_some());
    assert!(!attached.wait().unwrap().success());
    fs::write(
        s.0.join("compose.yaml"),
        "services: {bad: {image: demo, command: [/missing]}}",
    )
    .unwrap();
    s.call(&["compose", "up", "--exit-code-from", "bad"], 127);
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn init_supervises_foreground_jobs_services_and_compose() {
    let s = Store::new("init");
    // The command is a child of PID 1 in the same container.
    let check = "test \"$(cat /proc/1/comm)/$PPID\" = bolt-init/1 && cat && exit 11";
    let mut job = s
        .bolt()
        .args(["run", "--init", "demo", "sh", "-c", check])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    job.stdin.take().unwrap().write_all(b"input").unwrap();
    let result = job.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(11), "{result:?}");
    assert_eq!(result.stdout, b"input");
    s.call(&["run", "--init", "--read-only", "demo", "/missing"], 127);
    s.call(&["run", "--init", "demo", "/etc/alpine-release"], 126);

    s.call(
        &[
            "run", "-d", "--init", "--name", "app", "demo", "sleep", "60",
        ],
        0,
    );
    let name = s.call(&["exec", "app", "cat", "/proc/1/comm"], 0);
    assert_eq!(name.stdout, b"bolt-init\n");
    // The process holds no setting of the launcher, not even the arguments.
    let found = s.call(
        &[
            "exec",
            "app",
            "sh",
            "-c",
            "tr '\\0' ' ' </proc/1/cmdline; cat /proc/1/environ; ls /proc/1/fd",
        ],
        0,
    );
    let found = String::from_utf8(found.stdout).unwrap();
    assert!(found.starts_with("bolt-init "), "{found}");
    assert!(!found.contains('='), "{found}");
    assert_eq!(
        found
            .split_once(' ')
            .unwrap()
            .1
            .split_whitespace()
            .skip(1)
            .collect::<Vec<_>>(),
        ["0", "1", "2"]
    );
    // sleep has no handler for TERM. Only PID 1 may ignore it.
    let started = Instant::now();
    s.call(&["stop", "app"], 0);
    assert!(started.elapsed() < Duration::from_secs(2));

    let yaml = "services:\n  web: {image: demo, init: true, command: [sleep, '60']}\n";
    fs::write(s.0.join("compose.yaml"), yaml).unwrap();
    s.call(&["compose", "up", "-d"], 0);
    let name = s.call(&["compose", "exec", "web", "cat", "/proc/1/comm"], 0);
    assert_eq!(name.stdout, b"bolt-init\n");
}

/// Hold 100 files open in the command, as a careless parent process would.
fn with_open_files(mut cmd: Command) -> Command {
    let open = || match (0..100).all(|_| unsafe { libc::dup(2) } > 2) {
        true => Ok(()),
        false => Err(std::io::Error::last_os_error()),
    };
    // SAFETY: the closure only duplicates a descriptor of the new process.
    unsafe { cmd.pre_exec(open) };
    cmd
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn init_starts_below_a_process_with_many_open_files() {
    let s = Store::new("init-files");
    let check = "cat /proc/1/comm; ls /proc/1/fd";
    let seen = "bolt-init\n0\n1\n2\n";
    let call = |args: &[&str]| {
        let out = with_open_files(s.bolt()).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(call(&["run", "--init", "demo", "sh", "-c", check]), seen);
    call(&[
        "run", "-d", "--init", "--name", "app", "demo", "sleep", "60",
    ]);
    assert_eq!(call(&["exec", "app", "sh", "-c", check]), seen);
    s.call(&["stop", "app"], 0);
    let yaml = "services:\n  web: {image: demo, init: true, command: [sleep, '60']}\n";
    fs::write(s.0.join("compose.yaml"), yaml).unwrap();
    call(&["compose", "up", "-d"]);
    let found = call(&["compose", "exec", "-T", "web", "sh", "-c", check]);
    assert_eq!(found, seen);
}

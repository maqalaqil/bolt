//! End-to-end checks with a trusted Alpine rootfs. Limits work without setup
//! in a systemd user session. Set BOLT_TEST_CGROUP_PARENT to also check an
//! already delegated cgroup v2 subtree.
#[path = "common/affinity.rs"]
mod affinity;

use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const PARENT: &str = "BOLT_CGROUP_PARENT";

struct Store(PathBuf);
impl Drop for Store {
    fn drop(&mut self) {
        let _ = self.bolt().args(["stop", "-t", "0", "app"]).output();
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Store {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-limit-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let store = Self(path);
        let rootfs = env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
        let imported = store.bolt().args(["import", "limit"]).arg(rootfs).output();
        assert!(imported.as_ref().unwrap().status.success(), "{imported:?}");
        store
    }

    fn bolt(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_bolt"));
        c.env("BOLT_HOME", &self.0).env_remove(PARENT);
        c
    }

    fn run(&self, options: &[&str], script: &str) -> Output {
        self.bolt()
            .arg("run")
            .args(options)
            .args(["limit", "/bin/sh", "-ec", script])
            .output()
            .unwrap()
    }
}

/// Whether this account can ask systemd for a delegated cgroup.
fn session(store: &Store) -> bool {
    let uid = fs::metadata(&store.0).unwrap().uid();
    let base = env::var_os("XDG_RUNTIME_DIR")
        .map_or_else(|| PathBuf::from(format!("/run/user/{uid}")), PathBuf::from);
    base.join("systemd/private").exists()
}

fn cgroup(pid: u32) -> PathBuf {
    let text = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
    let path = text.lines().find_map(|l| l.strip_prefix("0::/")).unwrap();
    Path::new("/sys/fs/cgroup").join(path)
}

/// The only leaf that this launcher created below the parent.
fn leaf(parent: &Path, launcher: u32) -> PathBuf {
    let mut leaves = fs::read_dir(parent).unwrap().filter_map(|entry| {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        name.starts_with(&format!("bolt-{launcher}-"))
            .then(|| entry.path())
    });
    let found = leaves.next().expect("no cgroup for the job");
    assert!(leaves.next().is_none());
    found
}

fn eventually(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out");
        thread::sleep(Duration::from_millis(5));
    }
}

/// A systemd user manager that accepts connections and never answers fully.
/// Returns the runtime directory that leads to it.
fn hung_manager(store: &Store, trickle: bool) -> PathBuf {
    let runtime = store.0.join("runtime");
    fs::create_dir_all(runtime.join("systemd")).unwrap();
    let listener = UnixListener::bind(runtime.join("systemd/private")).unwrap();
    thread::spawn(move || {
        let mut clients: Vec<_> = Vec::new();
        for client in listener.incoming() {
            let mut client = client.unwrap();
            if trickle {
                // Each byte comes in time, but the answer never does.
                thread::spawn(move || {
                    while client.write_all(b"\n").is_ok() {
                        thread::sleep(Duration::from_millis(100));
                    }
                });
            } else {
                clients.push(client);
            }
        }
    });
    runtime
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn a_hung_systemd_ends_the_command_in_time() {
    for trickle in [false, true] {
        let store = Store::new(if trickle { "trickle" } else { "silent" });
        let began = Instant::now();
        let out = store
            .bolt()
            .env("XDG_RUNTIME_DIR", hung_manager(&store, trickle))
            .args(["run", "--memory=64m", "limit", "/bin/echo", "unexpected"])
            .output()
            .unwrap();
        let took = began.elapsed();
        assert_eq!(out.status.code(), Some(125), "{out:?}");
        assert!(out.stdout.is_empty(), "unexpected job execution");
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("within 5 seconds"), "{error}");
        assert!(took < Duration::from_secs(10), "{took:?}");
    }
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn a_hung_systemd_holds_up_no_other_service() {
    let store = Store::new("hung");
    fs::write(
        store.0.join("compose.yaml"),
        r#"
name: hung
services:
  plain:
    image: limit
    network_mode: none
    command: [sleep, "300"]
  limited:
    image: limit
    network_mode: none
    command: [sleep, "300"]
    mem_limit: 64m
"#,
    )
    .unwrap();
    let compose = |args: &[&str]| {
        let mut command = store.bolt();
        command.current_dir(&store.0).arg("compose").args(args);
        command
    };
    let mut up = compose(&["up", "-d"])
        .env("XDG_RUNTIME_DIR", hung_manager(&store, false))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let entered = || {
        let exec = compose(&["exec", "-T", "plain", "echo", "entered"]).output();
        exec.unwrap().stdout == b"entered\n"
    };
    eventually(entered);
    let began = Instant::now();
    for _ in 0..10 {
        assert!(entered());
    }
    let took = began.elapsed();
    // The other service was still waiting for systemd.
    assert!(up.try_wait().unwrap().is_none(), "{took:?}");
    println!("10 commands during the wait: {took:?}");
    let mut error = String::new();
    up.stderr
        .take()
        .unwrap()
        .read_to_string(&mut error)
        .unwrap();
    assert!(!up.wait().unwrap().success());
    assert!(error.contains("starting service limited"), "{error}");
    assert!(error.contains("within 5 seconds"), "{error}");
}

/// Start a job that prints one line and then waits for input.
fn hold(mut command: Command, options: &[&str], script: &str) -> (Child, String) {
    let mut child = command
        .arg("run")
        .args(options)
        .args(["limit", "/bin/sh", "-ec"])
        .arg(format!("{script}; read -r go"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    (child, line)
}

fn release(mut child: Child) {
    child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn refuse_to_run_without_the_requested_limits() {
    let store = Store::new("refuse");
    for (key, value, expected) in [
        // No session and no override, then a directory that is no cgroup.
        ("XDG_RUNTIME_DIR", &store.0, "enable-linger"),
        (PARENT, &store.0, PARENT),
    ] {
        for option in ["--memory=64m", "--cpus=0.375", "--pids-limit=8"] {
            let out = store
                .bolt()
                .env(key, value)
                .args(["run", option, "limit", "/bin/echo", "unexpected"])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(125), "{out:?}");
            assert!(out.stdout.is_empty(), "unexpected job execution");
            assert!(
                String::from_utf8_lossy(&out.stderr).contains(expected),
                "{out:?}"
            );
        }
        // Per-process limits and /dev/shm do not need a cgroup.
        let out = store
            .bolt()
            .env(key, value)
            .args(["run", "--ulimit=core=0", "--shm-size=1m", "limit"])
            .args(["/bin/sh", "-c", "ulimit -c"])
            .output()
            .unwrap();
        assert_eq!(out.stdout, b"0\n", "{out:?}");
    }
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS and optionally BOLT_TEST_CGROUP_PARENT"]
fn apply_limits_in_a_given_subtree() {
    let Some(parent) = env::var_os("BOLT_TEST_CGROUP_PARENT").map(PathBuf::from) else {
        return;
    };
    let store = Store::new("subtree");
    let mut command = store.bolt();
    command.env(PARENT, &parent);
    let (child, _) = hold(
        command,
        &["--memory-mb", "64", "--cpus", "0.375", "--pids-limit", "8"],
        "test -z \"${BOLT_CGROUP_PARENT+x}\"; echo ready",
    );
    let leaf = leaf(&parent, child.id());
    for (key, value) in [
        ("memory.max", "67108864"),
        ("cpu.max", "37500 100000"),
        ("pids.max", "8"),
    ] {
        assert_eq!(fs::read_to_string(leaf.join(key)).unwrap().trim(), value);
    }
    release(child);
    assert!(!leaf.exists(), "job cgroup still exists after reap");
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS and use a systemd session with CPU, cpuset and memory delegation"]
fn compose_applies_cpu_and_swap_controls_in_both_modes() {
    let store = Store::new("compose-limits");
    if !session(&store) {
        eprintln!("skipped: no systemd user session");
        return;
    }
    let cpu = affinity::allowed_cpu();
    fs::write(
        store.0.join("compose.yaml"),
        format!(
            r#"
services:
  check:
    image: limit
    cpu_period: 50000
    cpu_quota: 25000
    cpu_shares: 2
    cpuset: "{cpu}"
    mem_limit: 64m
    memswap_limit: 96m
    command:
      - cat
      - /sys/fs/cgroup/cpu.max
      - /sys/fs/cgroup/cpu.weight
      - /sys/fs/cgroup/cpuset.cpus
      - /sys/fs/cgroup/cpuset.cpus.effective
      - /sys/fs/cgroup/memory.swap.max
"#
        ),
    )
    .unwrap();
    for args in [&["up"][..], &["up", "--exit-code-from", "check"]] {
        let result = store
            .bolt()
            .current_dir(&store.0)
            .arg("compose")
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert_eq!(
            result.stdout,
            format!("25000 50000\n1\n{cpu}\n{cpu}\n33554432\n").as_bytes(),
            "{result:?}"
        );
    }
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn limits_need_no_setup_in_a_user_session() {
    let store = Store::new("session");
    if !session(&store) {
        let out = store.run(&["--memory=64m"], "echo unexpected");
        assert_eq!(out.status.code(), Some(125), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("enable-linger"));
        return;
    }
    let cpu = affinity::allowed_cpu();
    let (child, line) = hold(
        store.bolt(),
        &[
            "-m",
            "64m",
            "--memory-swap=96m",
            "--memory-reservation=32m",
            "--cpus=0.375",
            "--cpu-shares=1024",
            &format!("--cpuset-cpus={cpu}"),
            "--pids-limit=8",
        ],
        // The job sees its own limits and cannot change them.
        "cd /sys/fs/cgroup; ! (echo max >memory.max) 2>/dev/null; \
         echo $(cat /proc/self/cgroup memory.max pids.max cpu.max)",
    );
    assert_eq!(line, "0::/ 67108864 8 37500 100000\n");
    let launcher = cgroup(child.id());
    assert!(launcher.ends_with("launcher"), "{}", launcher.display());
    let parent = launcher.parent().unwrap().to_owned();
    let leaf = leaf(&parent, child.id());
    for (key, value) in [
        ("memory.max", "67108864"),
        ("memory.low", "33554432"),
        ("cpu.max", "37500 100000"),
        ("cpu.weight", "100"),
        ("cpuset.cpus", cpu.as_str()),
        ("cpuset.cpus.effective", cpu.as_str()),
        ("pids.max", "8"),
    ] {
        assert_eq!(
            fs::read_to_string(leaf.join(key)).unwrap().trim(),
            value,
            "{key}"
        );
    }
    release(child);
    // systemd collects the transient scope once the launcher has left.
    eventually(|| !parent.exists());

    // The shell needs one extra task for /bin/true before the trailing echo.
    for (limit, should_succeed) in [("1", false), ("2", true)] {
        let result = store.run(&["--pids-limit", limit], "/bin/true; echo ok");
        assert_eq!(result.status.success(), should_succeed, "{result:?}");
        if should_succeed {
            assert_eq!(result.stdout, b"ok\n");
        } else {
            assert!(result.stdout.is_empty());
            assert_ne!(result.status.code(), Some(125));
        }
    }
    // Scratch files count as memory, so this job exceeds its budget.
    let result = store.run(
        &["-m", "16m", "--memory-swap", "16m"],
        "head -c 64m /dev/zero >/tmp/big; echo unexpected",
    );
    assert!(!result.status.success() && result.stdout.is_empty());
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn commands_in_a_limited_service_share_its_budget() {
    let store = Store::new("service");
    if !session(&store) {
        return;
    }
    let start = |pids: &str| {
        let out = store
            .bolt()
            .args(["run", "-d", "--name", "app", "--pids-limit", pids])
            .args(["--ulimit=nofile=64:128", "limit", "sleep", "60"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    let exec = |script: &str| {
        store
            .bolt()
            .args(["exec", "app", "sh", "-ec", script])
            .output()
            .unwrap()
    };
    start("8");
    let out = exec(
        "cat /proc/1/cgroup /proc/self/cgroup /sys/fs/cgroup/pids.max; ulimit -Sn; ulimit -Hn",
    );
    assert_eq!(out.stdout, b"0::/\n0::/\n8\n64\n128\n", "{out:?}");
    assert!(store
        .bolt()
        .args(["stop", "-t", "0", "app"])
        .status()
        .unwrap()
        .success());
    start("1");
    let out = exec("echo unexpected");
    assert_eq!(out.status.code(), Some(125), "{out:?}");
    assert!(out.stdout.is_empty());
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn privileged_jobs_manage_cgroups_below_their_own() {
    let store = Store::new("nested");
    // Only an empty cgroup can pass controllers on, so move every member.
    let script = r#"
        cd /sys/fs/cgroup; test "$(cat /proc/self/cgroup)" = 0::/
        mkdir init; echo $$ >init/cgroup.procs; test -z "$(cat cgroup.procs)"
        echo +pids >cgroup.subtree_control
        mkdir -p work/deep; echo 5 >work/pids.max; cat work/pids.max /proc/self/cgroup
    "#;
    let plain = &["--privileged"][..];
    let limited = &["--privileged", "--pids-limit", "64"][..];
    if session(&store) {
        for options in [plain, limited] {
            let mut command = store.bolt();
            command.arg("run").args(options);
            command.args(["limit", "/bin/sh", "-ec", script]);
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            let child = command.spawn().unwrap();
            let name = format!("bolt-{}-0", child.id());
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success(), "{output:?}");
            assert_eq!(output.stdout, b"5\n0::/init\n");
            assert!(output.stderr.is_empty(), "{output:?}");
            let left = Command::new("find")
                .args(["/sys/fs/cgroup", "-name", &name])
                .output()
                .unwrap();
            assert!(left.stdout.is_empty(), "nested cgroups remain");
        }
    }
    // A limit is a promise. Without one, a host without cgroups is enough.
    let check = "test ! -e /sys/fs/cgroup/cgroup.procs";
    let run = |options: &[&str]| {
        let mut command = store.bolt();
        command.env(PARENT, "/tmp").arg("run").args(options);
        command.args(["limit", "/bin/sh", "-c", check]);
        command.output().unwrap().status.success()
    };
    assert!(run(plain));
    assert!(!run(limited));
    let output = store.run(&[], check);
    assert!(output.status.success(), "{output:?}");
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn shared_memory_has_the_requested_size() {
    let store = Store::new("shm");
    let out = store.run(
        &["--shm-size=2m", "--read-only"],
        "stat -c %a /dev/shm; head -c 2m /dev/zero >/dev/shm/a; echo full; \
         ! (echo more >/dev/shm/b) 2>/dev/null; echo done",
    );
    assert_eq!(out.stdout, b"1777\nfull\ndone\n", "{out:?}");
    for option in [
        "--shm-size=1",
        "--ulimit=nofile=2:1",
        "--memory=1",
        "--cpuset-cpus=x",
    ] {
        let out = store.run(&[option], "echo unexpected");
        assert_eq!(out.status.code(), Some(125), "{out:?}");
        assert!(out.stdout.is_empty(), "{option}");
    }
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn commands_enter_a_service_that_divided_its_cgroup() {
    let store = Store::new("divided");
    if !session(&store) {
        return;
    }
    // The kernel accepts no process in a cgroup that passes on memory, unlike
    // controllers that also work per thread, such as pids. A
    // command may also be in the way of the division, so the container repeats it.
    let script = "cd /sys/fs/cgroup; mkdir init; n=0; \
                  until echo +memory >cgroup.subtree_control; do n=$((n + 1)); [ $n -lt 500 ]; \
                  for p in $(cat cgroup.procs); do echo $p >init/cgroup.procs || true; done; \
                  done 2>/dev/null; touch /tmp/ready; exec sleep 60";
    // The command meets the division at a different point each time.
    for _ in 0..20 {
        let run = ["run", "-d", "--name", "app", "--privileged", "limit"];
        let mut command = store.bolt();
        let out = command.args(run).args(["sh", "-ec", script]).output();
        assert!(out.as_ref().unwrap().status.success(), "{out:?}");
        let mut last = None;
        eventually(|| {
            // Look only after the division, which also moves this command.
            let check = "test -e /tmp/ready && cat /proc/self/cgroup";
            let mut command = store.bolt();
            let out = command.args(["exec", "app", "sh", "-c", check]).output();
            let out = last.insert(out.unwrap());
            // Commands work before, during and after the division.
            assert!(out.stderr.is_empty(), "{out:?}");
            out.status.success()
        });
        assert_eq!(last.unwrap().stdout, b"0::/init\n");
        let mut command = store.bolt();
        let out = command.args(["stop", "-t", "0", "app"]).output();
        assert!(out.as_ref().unwrap().status.success(), "{out:?}");
    }
}

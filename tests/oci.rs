//! The OCI runtime commands, called like runc on bundles in a directory.
use serde_json::{json, Value};
use std::{
    env, fs,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::PathBuf,
    process::{Command, Output, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

struct Bundle(PathBuf);

impl Bundle {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-oci-{name}-{}", std::process::id()));
        fs::create_dir_all(path.join("rootfs")).unwrap();
        let archive = env::var("BOLT_TEST_ROOTFS").unwrap();
        let status = Command::new("tar")
            .args(["--no-same-owner", "-xf", &archive, "-C"])
            .arg(path.join("rootfs"))
            .status()
            .unwrap();
        assert!(status.success());
        Self(path)
    }

    /// What `runc spec --rootless` writes, without a terminal.
    fn config(&self, args: &[&str]) -> Value {
        let owner = fs::metadata(&self.0).unwrap();
        let caps = ["CAP_AUDIT_WRITE", "CAP_KILL", "CAP_NET_BIND_SERVICE"];
        json!({
            "ociVersion": "1.3.0",
            "process": {
                "user": {"uid": 0, "gid": 0},
                "args": args,
                "env": ["PATH=/usr/sbin:/usr/bin:/sbin:/bin"],
                "cwd": "/",
                "capabilities": {"bounding": caps, "effective": caps, "permitted": caps},
                "rlimits": [{"type": "RLIMIT_NOFILE", "hard": 1024, "soft": 512}],
                "noNewPrivileges": true
            },
            "root": {"path": "rootfs", "readonly": true},
            "hostname": "oci",
            "mounts": [
                {"destination": "/proc", "type": "proc", "source": "proc"},
                {"destination": "/dev", "type": "tmpfs", "source": "tmpfs",
                 "options": ["nosuid", "strictatime", "mode=755", "size=65536k"]},
                {"destination": "/dev/pts", "type": "devpts", "source": "devpts",
                 "options": ["nosuid", "noexec", "newinstance", "ptmxmode=0666", "mode=0620"]},
                {"destination": "/dev/shm", "type": "tmpfs", "source": "shm",
                 "options": ["nosuid", "noexec", "nodev", "mode=1777", "size=65536k"]},
                {"destination": "/sys", "type": "none", "source": "/sys",
                 "options": ["rbind", "nosuid", "noexec", "nodev", "ro"]}
            ],
            "annotations": {"org.example.key": "value"},
            "linux": {
                "uidMappings": [{"containerID": 0, "hostID": owner.uid(), "size": 1}],
                "gidMappings": [{"containerID": 0, "hostID": owner.gid(), "size": 1}],
                "namespaces": [{"type": "pid"}, {"type": "ipc"}, {"type": "uts"},
                    {"type": "mount"}, {"type": "cgroup"}, {"type": "user"}],
                "maskedPaths": ["/proc/keys", "/proc/missing", "/sys/firmware"],
                "readonlyPaths": ["/proc/sys"]
            }
        })
    }

    fn write(&self, config: &Value) {
        fs::write(self.0.join("config.json"), config.to_string()).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command
            .current_dir(&self.0)
            .args(["oci", "--root", "state"])
            .args(args)
            .stdin(Stdio::null());
        command
    }

    fn oci(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.oci(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn fails(&self, args: &[&str], reason: &str) {
        let output = self.oci(args);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(reason), "{args:?}: {error}");
    }

    /// `create` with its output in a file, because the container keeps the
    /// streams of its caller.
    fn create(&self, id: &str) {
        let file = fs::File::create(self.0.join("output")).unwrap();
        let status = self
            .command(&["create", "--pid-file", "pid", id])
            .stdout(file.try_clone().unwrap())
            .stderr(file)
            .status()
            .unwrap();
        assert!(status.success(), "{}", self.output());
    }

    fn output(&self) -> String {
        fs::read_to_string(self.0.join("output")).unwrap()
    }

    fn state(&self, id: &str) -> Value {
        serde_json::from_str(&self.ok(&["state", id])).unwrap()
    }

    fn until(&self, id: &str, status: &str) {
        let end = Instant::now() + Duration::from_secs(10);
        while self.state(id)["status"] != status {
            assert!(Instant::now() < end, "{}", self.state(id));
            sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Bundle {
    fn drop(&mut self) {
        for id in ["a", "b"] {
            self.oci(&["delete", "--force", id]);
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS"]
fn a_container_passes_through_the_specified_states() {
    let bundle = Bundle::new("lifecycle");
    bundle.write(&bundle.config(&["sh", "-c", "echo started; exec sleep 300"]));
    bundle.fails(&["state", "a"], "does not exist");
    bundle.fails(&["start", "a"], "does not exist");
    bundle.fails(&["kill", "a", "KILL"], "does not exist");
    bundle.fails(&["delete", "a"], "does not exist");
    bundle.ok(&["delete", "--force", "a"]);

    bundle.create("a");
    // Later changes of the configuration have no effect.
    bundle.write(&json!({}));
    let state = bundle.state("a");
    assert_eq!(state["status"], "created");
    assert_eq!(state["id"], "a");
    assert_eq!(state["annotations"]["org.example.key"], "value");
    let path = fs::canonicalize(&bundle.0).unwrap();
    assert_eq!(state["bundle"], path.to_str().unwrap());
    let pid = fs::read_to_string(bundle.0.join("pid")).unwrap();
    assert_eq!(state["pid"].to_string(), pid);
    assert_eq!(bundle.output(), "");
    bundle.write(&bundle.config(&["true"]));
    bundle.fails(&["create", "a"], "already exists");

    bundle.ok(&["start", "a"]);
    assert_eq!(bundle.state("a")["status"], "running");
    bundle.fails(&["start", "a"], "it is running");
    bundle.fails(&["delete", "a"], "still running");
    assert_eq!(bundle.state("a")["pid"].to_string(), pid);
    bundle.fails(&["kill", "a", "NOPE"], "signal");
    bundle.ok(&["kill", "a", "0"]);
    bundle.ok(&["kill", "a", "SIGKILL"]);
    bundle.until("a", "stopped");
    assert_eq!(bundle.output(), "started\n");
    assert_eq!(bundle.state("a")["pid"], 0);
    bundle.fails(&["start", "a"], "it is stopped");
    bundle.fails(&["kill", "a", "KILL"], "not running");
    bundle.ok(&["delete", "a"]);
    bundle.fails(&["state", "a"], "does not exist");
    assert_eq!(fs::read_dir(bundle.0.join("state")).unwrap().count(), 0);

    // The ID is free again, and an unstarted container can be deleted.
    bundle.write(&bundle.config(&["true"]));
    bundle.create("a");
    bundle.ok(&["delete", "a"]);
}

const INSIDE: &str = r#"
    echo "$(hostname) $(id -u) $$ $(ulimit -Sn) $(ulimit -Hn) $HOME"
    grep -E '^(CapEff|CapBnd|NoNewPrivs)' /proc/self/status | tr -d '\t' | tr '\n' ' '; echo
    (echo x >/file) 2>&1 | grep -o 'Read-only.*'
    (echo x >/proc/sys/kernel/domainname) 2>&1 | grep -o 'Read-only.*'
    cat /proc/keys; ls /sys/firmware
    echo data >/dev/null; echo data >/dev/shm/file; ls -l /dev/fd | grep -o '/proc.*'
    ls /proc/self/fd | wc -l; umask; readlink /dev/core
    awk '$5 == "/" && / master:/ {n++} END {print n+0}' /proc/self/mountinfo
"#;

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS"]
fn a_container_matches_its_configuration() {
    let bundle = Bundle::new("inside");
    bundle.write(&bundle.config(&["sh", "-c", INSIDE]));
    let mut command = bundle.command(&["run", "a"]);
    // SAFETY: umask is safe between fork and exec and has no failure mode.
    unsafe {
        command.pre_exec(|| {
            libc::umask(0o077);
            Ok(())
        })
    };
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let output = String::from_utf8(output.stdout).unwrap();
    let expected = "oci 0 1 512 1024 /root\n\
        CapEff:0000000020000420 CapBnd:0000000020000420 NoNewPrivs:1 \n\
        Read-only file system\nRead-only file system\n/proc/self/fd\n4\n0022\n/proc/kcore\n0\n";
    assert_eq!(output, expected);
    // Foreground containers leave nothing behind.
    bundle.fails(&["state", "a"], "does not exist");
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS"]
fn mounts_filters_and_settings_apply_in_order() {
    let bundle = Bundle::new("settings");
    fs::create_dir_all(bundle.0.join("data/sub")).unwrap();
    fs::write(bundle.0.join("data/file"), "content\n").unwrap();
    // A link in the image must stay inside of the image.
    std::os::unix::fs::symlink("/inside", bundle.0.join("rootfs/link")).unwrap();
    fs::create_dir(bundle.0.join("rootfs/inside")).unwrap();
    let script = "cat /link/new/file /one; (echo x >/one) 2>&1 | grep -o 'Read-only.*'; \
        echo x >/inside/new/sub/written; mkdir /tmp/denied || echo filtered; pwd; umask; \
        cat /proc/sys/kernel/msgmax /proc/self/oom_score_adj";
    let mut config = bundle.config(&["sh", "-c", script]);
    let mounts = config["mounts"].as_array_mut().unwrap();
    mounts.push(json!({"destination": "/tmp", "type": "tmpfs", "source": "tmpfs"}));
    mounts.push(json!({"destination": "/link/new", "source": "data", "options": ["bind"]}));
    mounts.push(json!({"destination": "/one", "source": "data/file", "options": ["rbind", "ro"]}));
    config["process"]["cwd"] = json!("/inside/created");
    config["process"]["oomScoreAdj"] = json!(500);
    config["process"]["user"]["umask"] = json!(0o077);
    config["linux"]["sysctl"] = json!({"kernel.msgmax": "4321"});
    config["linux"]["seccomp"] = json!({
        "defaultAction": "SCMP_ACT_ALLOW",
        "syscalls": [{"names": ["mkdir", "mkdirat"], "action": "SCMP_ACT_ERRNO"}]
    });
    for sealed in [true, false] {
        config["process"]["noNewPrivileges"] = json!(sealed);
        config["process"]["capabilities"] = json!({});
        bundle.write(&config);
        let output = bundle.oci(&["run", "a"]);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "content\ncontent\nRead-only file system\nfiltered\n/inside/created\n0077\n4321\n500\n",
            "{output:?}"
        );
        assert!(bundle.0.join("data/sub/written").exists());
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS"]
fn failures_are_reported_and_leave_nothing_behind() {
    let bundle = Bundle::new("failures");
    let change = |path: &str, value: Value| {
        let mut config = bundle.config(&["true"]);
        *config.pointer_mut(path).unwrap() = value;
        config
    };
    for (config, reason) in [
        (bundle.config(&["missing-program"]), "missing-program"),
        (change("/root/path", json!("nowhere")), "not a directory"),
        (change("/process/args", json!([])), "args"),
        (change("/linux/uidMappings", json!([])), "uidMappings"),
        (
            change(
                "/linux/namespaces/0",
                json!({"type": "pid", "path": "/proc/self/ns/net"}),
            ),
            "pid namespace",
        ),
        (
            change(
                "/mounts/0",
                json!({"destination": "/x", "type": "nofs", "source": "x"}),
            ),
            "nofs",
        ),
        (
            change(
                "/mounts/0",
                json!({"destination": "/x", "source": "/nowhere",
                "options": ["bind"]}),
            ),
            "/nowhere",
        ),
    ] {
        bundle.write(&config);
        for command in ["create", "run"] {
            bundle.fails(&[command, "a"], reason);
            bundle.fails(&["state", "a"], "does not exist");
        }
    }
    bundle.write(&bundle.config(&["true"]));
    bundle.fails(&["create", "../a"], "invalid container ID");
    bundle.fails(&["--systemd-cgroup", "create", "a"], "--systemd-cgroup");
    bundle.fails(&["create", "--unknown", "a"], "--unknown");
    bundle.fails(&["--log", "log", "--log-format", "json", "state", "a"], "a");
    let line: Value = serde_json::from_slice(&fs::read(bundle.0.join("log")).unwrap()).unwrap();
    assert_eq!(line["level"], "error");
    assert!(line["msg"].as_str().unwrap().contains("does not exist"));
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS"]
fn run_returns_the_status_and_containers_can_share_namespaces() {
    let bundle = Bundle::new("run");
    bundle.write(&bundle.config(&["sh", "-c", "exit 7"]));
    assert_eq!(bundle.oci(&["run", "a"]).status.code(), Some(7));
    bundle.write(&bundle.config(&["sh", "-c", "kill -9 $$; sleep 1; exit 3"]));
    assert_eq!(bundle.oci(&["run", "--keep", "a"]).status.code(), Some(3));
    assert_eq!(bundle.state("a")["status"], "stopped");
    bundle.ok(&["delete", "a"]);

    // Signals reach the program, which is the first process of its
    // namespace and so needs a handler.
    let script = "trap 'echo stopped; exit 5' TERM; echo ready; while :; do sleep 0.05; done";
    bundle.write(&bundle.config(&["sh", "-c", script]));
    let file = fs::File::create(bundle.0.join("output")).unwrap();
    let mut command = bundle.command(&["run", "a"]);
    let mut child = command.stdout(file).spawn().unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while bundle.output() != "ready\n" {
        assert!(Instant::now() < end);
        sleep(Duration::from_millis(10));
    }
    let pid = child.id().to_string();
    assert!(Command::new("kill").arg(&pid).status().unwrap().success());
    assert_eq!(child.wait().unwrap().code(), Some(5));
    assert_eq!(bundle.output(), "ready\nstopped\n");

    // A second container joins the namespaces of the first one, like the
    // containers of a pod.
    let mut config = bundle.config(&["sleep", "300"]);
    bundle.write(&config);
    bundle.create("a");
    bundle.ok(&["start", "a"]);
    let first = bundle.state("a")["pid"].to_string();
    config = bundle.config(&["sh", "-c", "hostname; ps | grep -c '[s]leep 300'"]);
    let linux = config["linux"].as_object_mut().unwrap();
    linux.remove("uidMappings");
    linux.remove("gidMappings");
    linux.insert(
        "namespaces".into(),
        json!([{"type": "mount"},
            {"type": "user", "path": format!("/proc/{first}/ns/user")},
            {"type": "pid", "path": format!("/proc/{first}/ns/pid")},
            {"type": "uts", "path": format!("/proc/{first}/ns/uts")}]),
    );
    config["hostname"] = json!("");
    bundle.write(&config);
    assert_eq!(bundle.ok(&["run", "b"]), "oci\n1\n");
    bundle.ok(&["delete", "--force", "a"]);
}

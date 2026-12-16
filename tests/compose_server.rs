//! `bolt compose` on Bolt's own server, which the first command starts.
#![cfg(target_os = "linux")]
use std::{
    env, fs,
    os::unix::fs::{symlink, DirBuilderExt},
    path::PathBuf,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Project(PathBuf);

impl Project {
    fn new(name: &str, yaml: &str) -> Self {
        let name = format!("bolt-cs-{name}-{}", std::process::id());
        let dir = env::temp_dir().canonicalize().unwrap().join(name);
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let project = Self(dir);
        fs::write(project.0.join("compose.yaml"), yaml).unwrap();
        let rootfs = env::var("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
        let out = project.bolt(&["import", "demo", &rootfs]);
        assert!(out.status.success(), "{out:?}");
        project
    }

    fn bolt(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", self.0.join("store"))
            .env("BOLT_COMPOSE_ENGINE", "1")
            .env_remove("COMPOSE_PROJECT_NAME")
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .args(args)
            .output()
            .unwrap()
    }

    fn run(&self, args: &[&str]) -> Output {
        let args: Vec<&str> = ["compose", "-p", "p"].iter().chain(args).copied().collect();
        self.bolt(&args)
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        let log = || fs::read_to_string(self.0.join("store/run/server.log"));
        assert!(out.status.success(), "{args:?}: {out:?}\n{:?}", log());
        String::from_utf8(out.stdout).unwrap()
    }

    fn ids(&self, services: &[&str]) -> Vec<String> {
        let args: Vec<&str> = ["ps", "-q"].iter().chain(services).copied().collect();
        let mut ids: Vec<String> = self.ok(&args).lines().map(str::to_owned).collect();
        ids.sort();
        ids
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.0.join(name), text).unwrap();
    }

    fn wait_for(&self, args: &[&str], expected: &str) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let out = self.run(args);
            if String::from_utf8_lossy(&out.stdout).contains(expected) {
                return;
            }
            assert!(Instant::now() < deadline, "{args:?}: {out:?}");
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = self.run(&["down", "-v", "-t", "1"]);
        // The server of this store runs in the background until it is told.
        let store = format!("BOLT_HOME={}", self.0.join("store").display());
        for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(process) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
                continue;
            };
            let read = |name: &str| fs::read(entry.path().join(name)).unwrap_or_default();
            let serves = read("cmdline").split(|b| *b == 0).nth(1) == Some(&b"serve"[..]);
            let mut variables = read("environ");
            variables.push(0);
            if serves && variables.split(|b| *b == 0).any(|v| v == store.as_bytes()) {
                // SAFETY: a signal to a process that was just identified.
                unsafe { libc::kill(process, libc::SIGTERM) };
                let end = Instant::now() + Duration::from_secs(30);
                while entry.path().join("exe").exists() && Instant::now() < end {
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A database, a job that checks it and two replicas that wait for the job.
fn yaml(value: u32) -> String {
    format!(
        r#"services:
  db:
    image: demo
    command: [sh, -c, "echo start >> /data/starts; echo ready $X; exec sleep 300"]
    environment: {{X: "{value}"}}
    init: true
    stop_grace_period: 1s
    volumes: ["data:/data"]
  once:
    image: demo
    command: [sh, -c, "while ! test -f /data/starts; do sleep 0.01; done"]
    volumes: ["data:/data"]
    depends_on: [db]
  web:
    image: demo
    command: [sleep, "300"]
    init: true
    stop_grace_period: 1s
    scale: 2
    depends_on: {{once: {{condition: service_completed_successfully}}}}
volumes: {{data: }}
networks: {{default: {{internal: true}}}}
"#
    )
    .replace("$X", "$$X")
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn host_folders_reach_containers_of_the_shared_server() {
    let project = Project::new(
        "binds",
        r#"services:
  a:
    image: demo
    command: [sh, -c, "echo out > /new/file; exec sleep 300"]
    init: true
    stop_grace_period: 1s
    volumes: ["./in:/in:ro", "./linked:/linked", "./missing/deep:/new", "data:/data"]
volumes: {data: }
networks: {default: {internal: true}}
"#,
    );
    fs::create_dir(project.0.join("in")).unwrap();
    project.write("in/file", "from the host");
    symlink("in", project.0.join("linked")).unwrap();
    project.ok(&["up", "-d"]);
    assert_eq!(
        project.ok(&["exec", "-T", "a", "cat", "/in/file"]),
        "from the host"
    );
    assert_eq!(
        project.ok(&["exec", "-T", "a", "cat", "/linked/file"]),
        "from the host"
    );
    let refused = project.run(&["exec", "-T", "a", "touch", "/in/no"]);
    assert!(!refused.status.success() && !project.0.join("in/no").exists());
    project.wait_for(&["exec", "-T", "a", "cat", "/new/file"], "out");
    assert_eq!(
        fs::read(project.0.join("missing/deep/file")).unwrap(),
        b"out\n"
    );
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn a_project_lives_on_the_shared_server() {
    let project = Project::new("life", &yaml(1));
    project.ok(&["up", "-d", "--wait"]);
    let (all, web) = (project.ids(&[]), project.ids(&["web"]));
    assert_eq!((all.len(), web.len()), (3, 2));
    project.wait_for(&["logs", "--no-color", "db"], "ready 1");

    project.ok(&["up", "-d", "--wait"]);
    assert_eq!(project.ids(&[]), all, "nothing changed");

    project.write("sent", "hello");
    project.ok(&["cp", "sent", "web:/tmp/sent"]);
    let got = project.ok(&["exec", "-T", "--index", "2", "web", "cat", "/tmp/sent"]);
    assert_eq!(got, "hello");
    project.ok(&["cp", "web:/tmp/sent", "back"]);
    assert_eq!(fs::read(project.0.join("back")).unwrap(), b"hello");

    project.ok(&["stop", "-t", "1", "web"]);
    assert_eq!(project.ids(&["web"]).len(), 0);
    project.ok(&["start", "web"]);
    assert_eq!(project.ids(&["web"]), web);
    let out = project.ok(&["run", "--rm", "-T", "--no-deps", "once", "echo", "single"]);
    assert_eq!(out, "single\n");

    project.ok(&["down", "-t", "1"]);
    assert!(project.ok(&["ps", "-aq"]).is_empty());
    project.ok(&["up", "-d", "db"]);
    project.wait_for(&["exec", "-T", "db", "wc", "-l", "/data/starts"], "2");
    project.ok(&["down", "-v", "-t", "1"]);
    assert!(project.ok(&["volumes", "-q"]).is_empty());
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn a_changed_service_is_replaced_and_keeps_its_data() {
    let project = Project::new("change", &yaml(1));
    project.ok(&["up", "-d", "--wait"]);
    let (db, web) = (project.ids(&["db"]), project.ids(&["web"]));
    project.write("compose.yaml", &yaml(2));
    project.ok(&["up", "-d", "--wait"]);
    assert_ne!(project.ids(&["db"]), db);
    assert_eq!(project.ids(&["web"]), web);
    project.wait_for(&["logs", "--no-color", "db"], "ready 2");
    let starts = project.ok(&["exec", "-T", "db", "cat", "/data/starts"]);
    assert_eq!(starts.lines().count(), 2, "{starts}");
    assert!(project.ok(&["ps"]).contains("p-db-1"));
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn a_dependent_waits_for_a_healthy_service() {
    let project = Project::new(
        "health",
        r#"services:
  db:
    image: demo
    command: [sh, -c, "sleep 1; echo up > /data/ready; exec sleep 300"]
    init: true
    stop_grace_period: 1s
    healthcheck: {test: [CMD, test, -f, /data/ready], interval: 200ms, timeout: 2s, retries: 50}
    volumes: ["data:/data"]
  app:
    image: demo
    command: [cat, /data/ready]
    volumes: ["data:/data"]
    depends_on: {db: {condition: service_healthy}}
volumes: {data: }
networks: {default: {internal: true}}
"#,
    );
    project.ok(&["up", "-d"]);
    project.wait_for(&["logs", "--no-color", "--no-log-prefix", "app"], "up");
    assert!(project.ok(&["ps"]).contains("(healthy)"));
}

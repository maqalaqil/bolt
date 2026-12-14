use std::{
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

struct Store(PathBuf);

impl Store {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = env::temp_dir().join(format!(
            "bolt-compose-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn bolt(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bolt"));
        cmd.current_dir(&self.0)
            .env("BOLT_HOME", self.0.join("store"));
        cmd
    }

    fn compose(&self, yaml: &str, args: &[&str], status: i32) -> Output {
        fs::write(self.0.join("compose.yaml"), yaml).unwrap();
        let out = self.bolt().arg("compose").args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(status), "{yaml}: {out:?}");
        out
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const EXAMPLE: &str = include_str!("../examples/compose.yaml");

#[test]
fn config_checks_dependencies_offline_and_roundtrips() {
    let store = Store::new();
    assert!(store
        .bolt()
        .args(["compose", "--help"])
        .output()
        .unwrap()
        .status
        .success());
    let output = store.compose(EXAMPLE, &["config"], 0);
    let normalized = String::from_utf8(output.stdout).unwrap();
    assert!(normalized.contains("$$RESULT"));
    assert_eq!(
        store
            .compose(&normalized, &["config", "--services"], 0)
            .stdout,
        b"prepare\ncheck\n"
    );
    let short="services:\n  a: {image: demo, command: [echo], depends_on: [z]}\n  z: {image: demo, command: [echo]}";
    assert_eq!(
        store.compose(short, &["config", "--services"], 0).stdout,
        b"z\na\n"
    );
    store.compose(
        "services: {job: {image: demo, command: [echo], cpus: 0.5, mem_limit: 64m, pids_limit: 8}}",
        &["config"],
        0,
    );
    assert!(!store.0.join("store").exists());
}

#[test]
fn reject_invalid_or_unsupported_jobs_before_launch() {
    let store = Store::new();
    for option in [
        "volumes: [/data]",
        "ports: ['1000:1000']",
        "network_mode: host",
        "privileged: true",
        "working_dir: relative",
        "cpus: 0",
        "mem_limit: 10",
        "pids_limit: 0",
        "environment: [SECRET]",
        "environment: [A=1, A=2]",
        "environment: {A: '${SECRET}'}",
        "depends_on: [missing]",
        "depends_on: [job]",
        "depends_on: {job: {condition: service_healthy}}",
        "read_only: true, read_only: false",
    ] {
        let yaml = format!("services:\n  job: {{image: demo, command: [echo], {option}}}");
        store.compose(&yaml, &["config"], 125);
    }
    for spec in [
        "services: {}",
        "services: {job: {image: demo, command: echo}}",
        "services: {job: {image: demo, command: []}}",
        "services: {job: {image: '-e', command: [echo]}}",
        "services: {job: {image: demo, command: [echo]}, job: {image: demo, command: [echo]}}",
        "services: {a: {image: demo, command: [echo], depends_on: [b]}, b: {image: demo, command: [echo], depends_on: [a]}}",
    ] {
        store.compose(spec, &["config"], 125);
    }
    store.compose(EXAMPLE, &["up", "-d"], 125);
    let large = format!("{EXAMPLE}\n#{}", "x".repeat(1_048_576));
    let out = store.compose(&large, &["config"], 125);
    assert!(String::from_utf8_lossy(&out.stderr).contains("exceeds 1 MiB"));
}

#[test]
#[ignore = "BOLT_TEST_ROOTFS=/absolute/path/alpine.tgz cargo test --test compose -- --ignored"]
fn actual_isolated_jobs_and_error_propagation() {
    let store = Store::new();
    let archive = env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
    let import = store
        .bolt()
        .args(["import", "alpine:demo"])
        .arg(archive)
        .output()
        .unwrap();
    assert!(import.status.success(), "{import:?}");
    let pull = store.compose(EXAMPLE, &["pull"], 0);
    assert_eq!(pull.stdout, b"alpine:demo ready\n");
    let out = store.compose(EXAMPLE, &["-f", "compose.yaml", "up"], 0);
    assert_eq!(out.stdout, b"prepared\nverified\n");

    let fail = EXAMPLE.replace("cat marker", "exit 41");
    assert!(store.compose(&fail, &["up"], 41).stdout.is_empty());
    let missing = EXAMPLE.replacen("alpine:demo", "missing:demo", 1);
    assert!(store.compose(&missing, &["up"], 125).stdout.is_empty());
}

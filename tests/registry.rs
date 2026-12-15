//! Tests for offline registration and real, optional archive materialization.
use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Command, Output},
};

struct Store(PathBuf);
impl Store {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bolt-pull-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bolt"));
        cmd.env("BOLT_HOME", &self.0);
        cmd
    }
}
impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn ok(out: Output) {
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn pending_pull_is_offline_and_manual_import_wins() {
    let store = Store::new("deferred");
    let deferred = ["pull", "--lazy", "example.invalid/test:v1", "test"];
    ok(store.cli().env("PATH", "").args(deferred).output().unwrap());
    let pending = store.0.join("pending/test");
    assert!(pending.exists());
    assert!(!store.0.join("tags/test").exists());
    let out = store
        .cli()
        .env("PATH", "")
        .args(["run", "test", "/bin/true"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(pending.exists());
    let input = store.0.join("input");
    for name in ["bin", "tmp", "dev", "proc"] {
        fs::create_dir_all(input.join(name)).unwrap();
    }
    let archive = store.0.join("layer.tar");
    let mut builder = tar::Builder::new(fs::File::create(&archive).unwrap());
    builder.append_dir_all(".", &input).unwrap();
    builder.finish().unwrap();
    ok(store
        .cli()
        .args(["import", "test"])
        .arg(&archive)
        .output()
        .unwrap());
    assert!(!pending.exists());
    assert!(store.0.join("tags/test").exists());
    assert!(!store
        .cli()
        .args(deferred)
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
#[ignore = "Set BOLT_TEST_DOCKER_ARCHIVE to the Alpine benchmark docker save tar, with crane on PATH"]
fn local_save_materializes_once_for_concurrent_jobs() {
    let store = Store::new("archive");
    let path = std::env::var_os("BOLT_TEST_DOCKER_ARCHIVE").expect("set BOLT_TEST_DOCKER_ARCHIVE");
    let copy = store.0.join("trusted image.tar");
    fs::copy(path, &copy).unwrap();
    let source = format!("docker-archive:{}", copy.display());
    ok(store
        .cli()
        .args(["pull", "--lazy", &source, "alpine"])
        .output()
        .unwrap());
    let mut jobs = [0, 1].map(|_| {
        store
            .cli()
            .args([
                "run",
                "alpine",
                "/bin/sh",
                "-ec",
                "test -s /etc/alpine-release",
            ])
            .spawn()
            .unwrap()
    });
    for job in &mut jobs {
        assert!(job.wait().unwrap().success());
    }
    assert_eq!(fs::read_dir(store.0.join("images")).unwrap().count(), 1);
    assert!(!store.0.join("pending/alpine").exists());
    fs::remove_file(&copy).unwrap();
    ok(store
        .cli()
        .env("PATH", "")
        .args(["run", "alpine", "/bin/true"])
        .output()
        .unwrap());
}

#[test]
fn reject_invalid_jobs_before_a_cold_pull() {
    let store = Store::new("invalid");
    fs::create_dir(store.0.join("pending")).unwrap();
    fs::write(store.0.join("pending/test"), "docker-archive:").unwrap();
    for args in [
        &["run", "--cpus", "0.0001", "test", "/bin/true"][..],
        &["pool", "--memory-mb", "8796093022208", "test", "/bin/true"],
        &["run", "--pids-limit", "2147483648", "test", "/bin/true"],
        &["snapshot", "--read-only", "target", "test", "/bin/true"],
        &["clone", "test", &"a".repeat(128), "--count", "2"],
        &["run", "test", ""],
    ] {
        let out = store.cli().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(125), "{args:?}: {out:?}");
        assert!(
            !store.0.join("pull-locks/test").exists(),
            "invalid request attempted a pull: {args:?}"
        );
    }
}

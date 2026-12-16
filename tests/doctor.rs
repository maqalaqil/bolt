//! Run the compiled `bolt doctor` and `bolt diag` on a host that can start
//! rootless containers: cargo test --test doctor -- --ignored
use serde_json::Value;
use std::{
    env, fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::PathBuf,
    process::{Command, Output},
};

const SECRET: &str = "s3cret-value-that-must-not-leak";

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn bolt(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command
            .args(args)
            .env("BOLT_HOME", self.0.join("store"))
            .current_dir(&self.0);
        command
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["id"] == id)
        .unwrap_or_else(|| panic!("no check named {id}: {report}"))
}

fn doctor(out: &Output) -> Value {
    let text = std::str::from_utf8(&out.stdout).unwrap();
    assert_eq!(
        text.lines().count(),
        1,
        "expected one line of JSON: {out:?}"
    );
    serde_json::from_str(text).unwrap()
}

#[test]
#[ignore = "needs a Linux host with unprivileged user namespaces"]
fn a_working_host_passes_and_gains_no_store() {
    let scratch = Scratch::new("doctor");
    let out = scratch.bolt(&["doctor", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let report = doctor(&out);
    assert_eq!(report["ok"], true);
    for id in ["account", "kernel", "namespaces", "overlay", "container"] {
        assert_eq!(check(&report, id)["status"], "ok", "{report}");
    }
    assert!(!scratch.0.join("store").exists(), "doctor created a store");

    let out = scratch.bolt(&["doctor"]).output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("Bolt works here."), "{text}");
}

#[test]
#[ignore = "needs a Linux host with unprivileged user namespaces"]
fn no_program_on_the_path_is_needed() {
    let scratch = Scratch::new("doctor-path");
    let out = scratch
        .bolt(&["doctor", "--json"])
        .env("PATH", "/nonexistent")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let report = doctor(&out);
    // Builds have their own engine, and networks need no program either.
    let checks = report["checks"].as_array().unwrap();
    assert!(
        checks.iter().all(|check| check["id"] != "build"),
        "{report}"
    );
    for id in ["bridge", "outbound"] {
        assert_eq!(check(&report, id)["status"], "ok", "{report}");
    }
}

#[test]
#[ignore = "needs a Linux host with unprivileged user namespaces"]
fn a_blocked_host_fails_with_status_one() {
    // Inside this namespace no further user namespace may be created.
    let scratch = Scratch::new("doctor-blocked");
    let script = "echo 0 > /proc/sys/user/max_user_namespaces && exec \"$0\" doctor --json";
    let out = Command::new("unshare")
        .args(["-Ur", "sh", "-ec", script, env!("CARGO_BIN_EXE_bolt")])
        .env("BOLT_HOME", scratch.0.join("store"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let report = doctor(&out);
    assert_eq!(report["ok"], false);
    let namespaces = check(&report, "namespaces");
    assert_eq!(namespaces["status"], "fail");
    assert!(
        namespaces["fix"].as_str().unwrap().contains("user"),
        "{namespaces}"
    );
}

#[test]
#[ignore = "needs a Linux host with unprivileged user namespaces"]
fn a_report_holds_no_secrets_names_or_private_paths() {
    let scratch = Scratch::new("diag");
    let store = scratch.0.join("store");
    let names = ["tags", "volumes", "services"].map(|kind| store.join(kind));
    for dir in &names {
        fs::create_dir_all(dir.join(format!("private-{SECRET}"))).unwrap();
    }
    let parent = format!("/sys/fs/cgroup/{SECRET}");
    let report = |args: &[&str]| {
        let mut command = scratch.bolt(args);
        command
            .env("API_TOKEN", SECRET)
            .env("BOLT_TOKEN", SECRET)
            .env("DOCKER_AUTH_CONFIG", SECRET)
            .env("BOLT_CGROUP_PARENT", &parent)
            .env("HOME", &scratch.0);
        command.output().unwrap()
    };
    let out = report(&["diag", "report"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let path = scratch.0.join("bolt-report-1.json");
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
    let text = fs::read_to_string(&path).unwrap();
    let host = fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
    for hidden in [
        SECRET,
        "API_TOKEN",
        "BOLT_TOKEN",
        scratch.0.to_str().unwrap(),
    ] {
        assert!(!text.contains(hidden), "{hidden} leaked: {text}");
    }
    if host.trim().len() > 3 && host.trim() != "localhost" {
        assert!(!text.contains(host.trim()), "host name leaked: {text}");
    }
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["store"]["images"], 1);
    assert_eq!(value["variables_set"][0], "BOLT_CGROUP_PARENT");

    // A second report never replaces the first or any other file.
    assert!(report(&["diag", "report"]).status.success());
    assert!(scratch.0.join("bolt-report-2.json").exists());
    let out = report(&["diag", "report", "-o", "bolt-report-1.json"]);
    assert_eq!(out.status.code(), Some(125), "{out:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), text);

    let out = report(&["diag", "report", "-o", "-"]);
    let printed = String::from_utf8(out.stdout).unwrap();
    assert!(!printed.contains(SECRET), "{printed}");
    serde_json::from_str::<Value>(&printed).unwrap();
}

#[test]
fn unknown_options_are_rejected() {
    let scratch = Scratch::new("doctor-usage");
    for args in [
        &["doctor", "--fix"][..],
        &["doctor", "--json", "extra"],
        &["diag"],
        &["diag", "logs"],
        &["diag", "report", "--all"],
        &["diag", "report", "-o"],
    ] {
        let out = scratch.bolt(args).output().unwrap();
        assert_eq!(out.status.code(), Some(125), "{args:?}: {out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("usage:"));
    }
}

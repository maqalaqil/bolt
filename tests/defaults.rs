//! Exercise Docker save metadata end to end without a registry or Docker daemon.
mod common;

use serde_json::{json, Value};
use std::{env, fs, os::unix::fs::DirBuilderExt, path::PathBuf, process::Command};

struct Store(PathBuf);

impl Store {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-defaults-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn call(&self, args: &[&str], code: i32) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", self.0.join("store"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn source(&self, tag: &str, config: Value) -> String {
        let file = self.0.join(format!("{tag}.tar"));
        common::archive(&file, config);
        format!("docker-archive:{}", file.display())
    }

    fn inspect(&self, tag: &str) -> Value {
        serde_json::from_str(&self.call(&["image", "inspect", tag], 0)).unwrap()
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn app() -> Value {
    json!({
        "Entrypoint": ["/bin/sh", "-ec", r#"printf '%s|%s|%s|%s|%s|%s\n' "$PWD" "$MODE" "$KEEP" "$#" "$1" "$2""#, "app"],
        "Cmd": ["two words", "$HOME"],
        "Env": ["MODE=image", "KEEP=x=y"],
        "WorkingDir": "/etc",
        "User": "0:0"
    })
}

const DEFAULT_OUTPUT: &str = "/etc|image|x=y|2|two words|$HOME\n";

#[test]
#[ignore = "requires Linux namespaces, crane and BOLT_TEST_ROOTFS"]
fn lazy_run_applies_image_defaults_and_explicit_overrides() {
    let s = Store::new("run");
    let source = s.source("app", app());
    s.call(&["pull", "--lazy", &source, "app"], 0);
    assert_eq!(s.call(&["run", "--read-only", "app"], 0), DEFAULT_OUTPUT);
    fs::remove_file(s.0.join("app.tar")).unwrap();
    assert_eq!(s.inspect("app")["Config"], app());
    assert_eq!(
        s.call(
            &["run", "-e", "MODE=cli", "-w", "/", "app", "--flag", ""],
            0
        ),
        "/|cli|x=y|2|--flag|\n"
    );
    assert_eq!(
        s.call(&["run", "--entrypoint", "/bin/echo", "app"], 0),
        "\n"
    );
    assert_eq!(
        s.call(
            &[
                "run",
                "--entrypoint",
                "",
                "app",
                "/bin/sh",
                "-ec",
                r#"echo "$MODE:$PWD""#
            ],
            0
        ),
        "image:/etc\n"
    );
    s.call(&["run", "--entrypoint=", "app"], 125);
    assert_eq!(s.call(&["run", "app"], 0), DEFAULT_OUTPUT);
}

#[test]
#[ignore = "requires Linux namespaces, crane and BOLT_TEST_ROOTFS"]
fn clones_snapshots_and_parallel_jobs_share_only_image_defaults() {
    let s = Store::new("branches");
    let source = s.source("app", app());
    s.call(&["pull", &source, "app"], 0);
    s.call(&["clone", "app", "copy"], 0);
    s.call(
        &[
            "snapshot",
            "copy",
            "seed",
            "/bin/sh",
            "-ec",
            r#"test "$MODE:$PWD" = image:/etc && echo saved >/tmp/ready"#,
        ],
        0,
    );
    s.call(&[
        "run", "--snapshot", "child", "--entrypoint", "", "-e", "MODE=setup", "-w", "/",
        "seed", "/bin/sh", "-ec",
        r#"test "$MODE:$PWD" = setup:/ && test "$(cat /tmp/ready)" = saved && echo child >/tmp/ready"#,
    ], 0);
    for tag in ["copy", "seed", "child"] {
        assert_eq!(s.inspect(tag)["Config"], app());
        assert_eq!(s.call(&["run", tag], 0), DEFAULT_OUTPUT);
    }
    assert_eq!(
        s.call(&["run", "--entrypoint=/bin/cat", "child", "/tmp/ready"], 0),
        "child\n"
    );
    assert_eq!(
        s.call(
            &[
                "pool",
                "--size",
                "3",
                "--parallel",
                "2",
                "--runs",
                "6",
                "seed"
            ],
            0
        ),
        DEFAULT_OUTPUT.repeat(6)
    );
}

#[test]
#[ignore = "requires Linux namespaces, crane and BOLT_TEST_ROOTFS"]
fn same_filesystem_keeps_distinct_defaults_across_refresh_and_import() {
    let s = Store::new("refresh");
    let first = s.source("first", app());
    let second = s.source("second", json!({"Cmd": ["/bin/echo", "second"]}));
    s.call(&["pull", &first, "first"], 0);
    s.call(&["pull", &second, "second"], 0);
    let original = s.inspect("first");
    let other = s.inspect("second");
    assert!(original["BoltRootFSDigest"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
    assert_eq!(original["BoltRootFSDigest"], other["BoltRootFSDigest"]);
    assert_ne!(original["Id"], other["Id"]);
    assert_eq!(s.call(&["run", "first"], 0), DEFAULT_OUTPUT);
    assert_eq!(s.call(&["run", "second"], 0), "second\n");

    let invalid = s.source(
        "broken",
        json!({"Cmd": ["false"], "WorkingDir": "relative"}),
    );
    s.call(&["pull", &invalid, "first"], 125);
    assert_eq!(s.inspect("first"), original);
    assert_eq!(s.call(&["run", "first"], 0), DEFAULT_OUTPUT);

    // An explicit refresh can change metadata even when the layer is unchanged.
    s.call(&["pull", &second, "first"], 0);
    assert_eq!(s.inspect("first")["Id"], other["Id"]);
    assert_eq!(s.call(&["run", "first"], 0), "second\n");
    s.call(&["pull", &first, "first"], 0);
    assert_eq!(s.inspect("first")["Id"], original["Id"]);

    s.call(
        &["import", "first", &env::var("BOLT_TEST_ROOTFS").unwrap()],
        0,
    );
    assert_eq!(s.call(&["run", "first"], 0), "");
    s.call(
        &[
            "run",
            "first",
            "/bin/sh",
            "-ec",
            r#"test "$PWD" = / && test -z "$MODE$KEEP""#,
        ],
        0,
    );
    assert_eq!(s.call(&["run", "second"], 0), "second\n");
}

#[test]
#[ignore = "requires crane and BOLT_TEST_ROOTFS"]
fn image_user_applies_to_a_command_override() {
    if std::env::var("BOLT_TEST_USERMAP").as_deref() != Ok("1") {
        return;
    }
    let s = Store::new("user");
    let source = s.source("app", json!({"Cmd": ["/usr/bin/id", "-u"], "User": "1001"}));
    s.call(&["pull", &source, "app"], 0);
    assert_eq!(s.inspect("app")["Config"]["User"], "1001");
    assert_eq!(s.call(&["run", "app"], 0), "1001\n");
    assert_eq!(
        s.call(&["run", "--entrypoint=/bin/sh", "app", "-c", "id -u"], 0),
        "1001\n"
    );
}

#[test]
#[ignore = "requires Linux namespaces, crane and BOLT_TEST_ROOTFS"]
fn detached_cli_uses_the_configured_program() {
    let s = Store::new("detached");
    let source = s.source(
        "service",
        json!({
            "Entrypoint": ["/bin/sh", "-ec"],
            "Cmd": [r#"echo "$MESSAGE $PWD"; exec sleep 30"#],
            "Env": ["MESSAGE=ready"],
            "WorkingDir": "/tmp"
        }),
    );
    s.call(&["pull", &source, "service"], 0);
    assert_eq!(
        s.call(&["run", "-d", "--name", "probe", "service"], 0),
        "probe\n"
    );
    let ready = (0..80).any(|_| {
        if s.call(&["logs", "probe"], 0) == "ready /tmp\n" {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
        false
    });
    s.call(&["stop", "probe"], 0);
    assert!(
        ready,
        "the saved entrypoint did not print its readiness message"
    );
}

//! Run with BOLT_TEST_ROOTFS=/absolute/path/to/alpine.tar cargo test --test pool -- --ignored.
use serde_json::Value;
use std::{env, fs, os::unix::fs::DirBuilderExt, path::PathBuf, process::Command};

struct Store(PathBuf);

impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Store {
    fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bolt"));
        cmd.env("BOLT_HOME", &self.0);
        cmd
    }
    fn batch(&self, cmd: &str, code: i32) -> (Vec<u8>, Value) {
        let out = self
            .cli()
            .args([
                "pool",
                "--size",
                "3",
                "--runs",
                "7",
                "-w",
                "/tmp",
                "-e",
                "MARKER=ok",
                "test",
                "/bin/sh",
                "-ec",
                cmd,
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        let stderr = std::str::from_utf8(&out.stderr).unwrap();
        let line = stderr
            .lines()
            .find_map(|l| l.strip_prefix("bolt pool: "))
            .unwrap();
        (out.stdout, serde_json::from_str(line).unwrap())
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn isolated_prepared_jobs() {
    let path = env::temp_dir().join(format!("bolt-pool-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    let s = Store(path);
    let archive = env::var_os("BOLT_TEST_ROOTFS").expect("supply Alpine fixture");
    let imported = s
        .cli()
        .args(["import", "test"])
        .arg(archive)
        .output()
        .unwrap();
    assert!(imported.status.success(), "{imported:?}");
    let (out, r) = s.batch(
        r#"
        test "$$" = 1
        test "$PWD" = /tmp
        test ! -e marker
        test "$MARKER" = ok
        echo "$MARKER" >marker
        cat marker
        test "$(grep -c ':' /proc/net/dev)" = 1
        grep -q '^NoNewPrivs:[[:space:]]*1$' /proc/self/status
    "#,
        0,
    );
    assert_eq!(out, b"ok\n".repeat(7));
    assert_eq!(r["runs"], 7);
    assert_eq!(r["size"], 3);
    assert_eq!(r["successes"], 7);
    assert_eq!(r["failures"], 0);
    let median = |key: &str| r[key]["median"].as_f64().unwrap();
    assert!(median("dispatch_to_exec_ms") <= median("dispatch_to_exit_ms"));
    let (out, r) = s.batch("echo ran; exit 37", 37);
    assert_eq!(out, b"ran\n".repeat(7));
    assert_eq!(r["failures"], 7);
    assert_eq!(r["dispatch_to_exec_ms"], Value::Null);
    let bad = s
        .cli()
        .args([
            "pool",
            "--size",
            "3",
            "--runs",
            "5",
            "-w",
            "/missing",
            "test",
            "/bin/true",
        ])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(125));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("worker exited during setup"));
    assert_eq!(fs::read_dir(s.0.join("launch")).unwrap().count(), 0);
}

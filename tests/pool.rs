//! Run with BOLT_TEST_ROOTFS=/absolute/path/to/alpine.tar cargo test --test pool -- --ignored.
use serde_json::Value;
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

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
                "-e",
                &format!(
                    "HOST_NETNS={}",
                    fs::read_link("/proc/self/ns/net").unwrap().display()
                ),
                "test",
                "/bin/sh",
                "-ec",
                cmd,
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        (out.stdout, summary(&out.stderr))
    }
}

fn summary(stderr: &[u8]) -> Value {
    let line = std::str::from_utf8(stderr)
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("bolt pool: "))
        .unwrap();
    serde_json::from_str(line).unwrap()
}

// A barrier tests actual overlap without requiring any particular launch speed.
// Hold both workers on stdin and release one per refill. EOF lets the last two
// succeed, while the first three fail and must still be replenished.
fn check_parallel(s: &Store) {
    let mut batch = s
        .cli()
        .args([
            "pool",
            "--size",
            "3",
            "--parallel",
            "2",
            "--runs",
            "5",
            "test",
            "/bin/sh",
            "-ec",
            r#"
            test ! -e /tmp/marker
            echo fresh >/tmp/marker
            echo ready
            if read -r token; then
                exit 37
            fi
        "#,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = batch.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if tx.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let mut stdin = batch.stdin.take().unwrap();
    for i in 0..5 {
        if i >= 2 {
            stdin.write_all(b"\n").unwrap();
        }
        assert_eq!(rx.recv_timeout(Duration::from_secs(30)).unwrap(), "ready");
    }
    drop(stdin);
    let result = batch.wait_with_output().unwrap();
    reader.join().unwrap();
    assert_eq!(result.status.code(), Some(37), "{result:?}");
    assert!(rx.try_recv().is_err());
    let r = summary(&result.stderr);
    assert_eq!(r["runs"], 5);
    assert_eq!(r["parallel"], 2);
    assert_eq!(r["peak_in_flight"], 2);
    assert_eq!(r["failures"], 3);
    assert_eq!(r["successes"], 2);
    assert!(r["dispatch_to_exit_ms"]["median"].is_number());

    let missing = s
        .cli()
        .args([
            "pool",
            "--size",
            "2",
            "--parallel",
            "2",
            "--runs",
            "5",
            "test",
            "/missing-command",
        ])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(127), "{missing:?}");
    let r = summary(&missing.stderr);
    assert_eq!(r["failures"], 5);
    assert_eq!(r["successes"], 0);
    assert_eq!(r["dispatch_to_exec_ms"], Value::Null);
    assert_eq!(r["dispatch_to_exit_ms"], Value::Null);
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
        # Some kernels create dormant tunnel devices in every new network
        # namespace. Verify the namespace, link state and routes directly.
        test "$(readlink /proc/self/ns/net)" != "$HOST_NETNS"
        links=$(ip link show)
        if echo "$links" | grep -Eq '[<,]UP[,>]'; then exit 1; fi
        routes=$(ip route show)
        test -z "$routes"
        grep -q 'lo:' /proc/net/dev
        expected=1
        # Setuid programs need several identities. Otherwise they stay off.
        if test "$(grep -c . /proc/self/uid_map)" -gt 1; then expected=0; fi
        grep -q "^NoNewPrivs:[[:space:]]*$expected\$" /proc/self/status
    "#,
        0,
    );
    assert_eq!(out, b"ok\n".repeat(7));
    assert_eq!(r["runs"], 7);
    assert_eq!(r["size"], 3);
    assert_eq!(r["parallel"], 1);
    assert_eq!(r["peak_in_flight"], 1);
    assert_eq!(r["successes"], 7);
    assert_eq!(r["failures"], 0);
    let median = |key: &str| r[key]["median"].as_f64().unwrap();
    assert!(median("dispatch_to_exec_ms") <= median("dispatch_to_exit_ms"));
    let (out, r) = s.batch("echo ran; exit 37", 37);
    assert_eq!(out, b"ran\n".repeat(7));
    assert_eq!(r["failures"], 7);
    assert_eq!(r["dispatch_to_exec_ms"], Value::Null);
    check_parallel(&s);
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

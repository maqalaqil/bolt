//! End-to-end checks with a trusted Alpine rootfs. Set BOLT_TEST_CGROUP_PARENT
//! for an additional live check of an already delegated cgroup v2 subtree.
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Command, Stdio},
};

struct Store(PathBuf);
impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
#[ignore = "set BOLT_TEST_ROOTFS and optionally BOLT_TEST_CGROUP_PARENT"]
fn fail_closed_and_check_delegated_limits() {
    let rootfs = env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
    let store = Store(env::temp_dir().join(format!("bolt-limit-test-{}", std::process::id())));
    fs::DirBuilder::new().mode(0o700).create(&store.0).unwrap();
    let bolt = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_bolt"));
        c.env("BOLT_HOME", &store.0)
            .env_remove("BOLT_CGROUP_PARENT");
        c
    };
    let imported = bolt()
        .args(["import", "limit"])
        .arg(rootfs)
        .output()
        .unwrap();
    assert!(imported.status.success(), "{imported:?}");
    let opts = [
        "run",
        "--memory-mb",
        "64",
        "--cpus",
        "0.375",
        "--pids-limit",
        "8",
        "limit",
    ];
    let mut no_delegation = bolt();
    let mut ordinary_dir = bolt();
    ordinary_dir.env("BOLT_CGROUP_PARENT", &store.0);
    for cmd in [&mut no_delegation, &mut ordinary_dir] {
        let out = cmd
            .args(opts)
            .args(["/bin/echo", "unexpected"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(125), "{out:?}");
        assert!(out.stdout.is_empty(), "unexpected job execution");
        assert!(String::from_utf8_lossy(&out.stderr).contains("BOLT_CGROUP_PARENT"));
    }

    let Some(parent) = env::var_os("BOLT_TEST_CGROUP_PARENT") else {
        return;
    };
    // Hold the child open until the test has inspected the kernel values.
    let mut child = bolt()
        .env("BOLT_CGROUP_PARENT", &parent)
        .args(opts)
        .args([
            "/bin/sh",
            "-ec",
            "test -z \"${BOLT_CGROUP_PARENT+x}\"; cat /proc/self/cgroup; read -r go",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut membership = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut membership)
        .unwrap();
    let name = membership.trim_end().rsplit('/').next().unwrap();
    assert!(
        name.starts_with(&format!("bolt-{}-", child.id())),
        "{membership:?}"
    );
    let leaf = PathBuf::from(&parent).join(name);
    for (key, value) in [
        ("memory.max", "67108864"),
        ("cpu.max", "37500 100000"),
        ("pids.max", "8"),
    ] {
        assert_eq!(fs::read_to_string(leaf.join(key)).unwrap().trim(), value);
    }
    child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    assert!(child.wait().unwrap().success());
    assert!(!leaf.exists(), "job cgroup still exists after reap");

    // The shell needs one extra task for /bin/true before the trailing echo.
    for (limit, should_succeed) in [("1", false), ("2", true)] {
        let result = bolt()
            .env("BOLT_CGROUP_PARENT", &parent)
            .args([
                "run",
                "--pids-limit",
                limit,
                "limit",
                "/bin/sh",
                "-ec",
                "/bin/true; echo ok",
            ])
            .output()
            .unwrap();
        assert_eq!(result.status.success(), should_succeed, "{result:?}");
        if should_succeed {
            assert_eq!(result.stdout, b"ok\n");
        } else {
            assert!(result.stdout.is_empty());
            assert_ne!(result.status.code(), Some(125));
        }
    }
}

//! Exercise the compiled CLI against a trusted Alpine minirootfs on Linux.
//! BOLT_TEST_ROOTFS=/absolute/path/alpine.tgz cargo test --test containers -- --ignored

use std::{
    env, fs,
    io::{Read, Write},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

const TAG: &str = "test:alpine";

struct Store(PathBuf);

impl Store {
    fn bolt(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bolt"));
        cmd.env("BOLT_HOME", &self.0)
            .env("HOST_ONLY_SENTINEL", "private");
        cmd
    }

    fn run(&self, args: &[&str], expected: i32) {
        let out = self.bolt().arg("run").args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(expected), "{args:?}: {out:?}");
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn success(out: Output) {
    assert!(out.status.success(), "{out:?}");
}

#[test]
#[ignore = "BOLT_TEST_ROOTFS=/absolute/path/alpine.tgz cargo test --test containers -- --ignored"]
fn disposable_containers() {
    let archive = PathBuf::from(env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS"));
    assert!(
        archive.is_absolute() && archive.is_file(),
        "expected an absolute Alpine rootfs archive path"
    );
    let path = env::temp_dir().join(format!("bolt-cli-test-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    let store = Store(path);
    success(
        store
            .bolt()
            .args(["import", TAG])
            .arg(archive)
            .output()
            .unwrap(),
    );

    let checks = r#"
        test "$$" -eq 1
        test "$(hostname)" = isolated
        test "$PWD" = /tmp
        test "$VALUE" = 'a b=c'
        test -z "${HOST_ONLY_SENTINEL+x}${BOLT_HOME+x}"
        grep -q '^CapEff:[[:space:]]*00000000a80425fb$' /proc/self/status
        expected=1
        # Setuid programs need several identities. Otherwise they stay off.
        if test "$(grep -c . /proc/self/uid_map)" -gt 1; then expected=0; fi
        grep -q "^NoNewPrivs:[[:space:]]*$expected\$" /proc/self/status
        # Some kernels create dormant tunnel devices in every new network
        # namespace. Verify the namespace, link state and routes directly.
        test "$(readlink /proc/self/ns/net)" != "$HOST_NETNS"
        links=$(ip link show)
        if echo "$links" | grep -Eq '[<,]UP[,>]'; then exit 1; fi
        routes=$(ip route show)
        test -z "$routes"
        grep -q 'lo:' /proc/net/dev
        echo dirty > /etc/alpine-release
        echo marker > isolation-test
    "#;
    store.run(
        &[
            "--rm",
            "--network",
            "none",
            "--hostname",
            "isolated",
            "-w",
            "/tmp",
            "-e",
            "VALUE=a b=c",
            "-e",
            &format!(
                "HOST_NETNS={}",
                fs::read_link("/proc/self/ns/net").unwrap().display()
            ),
            TAG,
            "/bin/sh",
            "-ec",
            checks,
        ],
        0,
    );

    // Both copies must write the same pathname before either reads it back.
    // Use pipes as a barrier, so the test doesn't depend on scheduling sleeps.
    let script = r#"
        test ! -e /tmp/isolation-test
        test -s /etc/alpine-release
        test "$(cat /etc/alpine-release)" != dirty
        echo "$1" > /tmp/isolation-test
        echo ready
        read -r go
        test "$(cat /tmp/isolation-test)" = "$1"
    "#;
    let mut jobs = ["one", "two"].map(|token| {
        store
            .bolt()
            .args(["run", TAG, "/bin/sh", "-ec", script, "sh", token])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    });
    for job in &mut jobs {
        let mut ready = [0; 6];
        job.stdout.as_mut().unwrap().read_exact(&mut ready).unwrap();
        assert_eq!(&ready, b"ready\n");
    }
    for mut job in jobs {
        job.stdin.take().unwrap().write_all(b"go\n").unwrap();
        success(job.wait_with_output().unwrap());
    }

    let readonly = r#"
        test ! -e /tmp/isolation-test
        if touch /tmp/forbidden; then exit 1; fi
        test ! -e /tmp/forbidden
        if echo dirty > /etc/alpine-release; then exit 1; fi
        grep -q ' / [^ ]*ro[, ]' /proc/self/mountinfo
    "#;
    store.run(&["--read-only", TAG, "/bin/sh", "-ec", readonly], 0);
    store.run(&[TAG, "/bin/sh", "-c", "exit 37"], 37);
    store.run(&[TAG, "/missing-command"], 127);
    store.run(&[TAG, "/etc"], 126);
    store.run(&["--workdir", "/missing-path", TAG, "/bin/true"], 125);
    assert_eq!(fs::read_dir(store.0.join("launch")).unwrap().count(), 0);
}

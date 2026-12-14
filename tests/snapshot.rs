//! Validate actual namespace capture from a trusted Alpine fixture.
use std::{env, fs, os::unix::fs::DirBuilderExt, path::PathBuf, process::Command};
struct Store(PathBuf);
impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
#[ignore = "BOLT_TEST_ROOTFS=/path/to/alpine.tar cargo test --test snapshot -- --ignored"]
fn capture_and_fork() {
    let store = Store(env::temp_dir().join(format!("bolt-branches-{}", std::process::id())));
    fs::DirBuilder::new().mode(0o700).create(&store.0).unwrap();
    let job = |args: &[&str], code| {
        let out = Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", &store.0)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
    };
    job(
        &["import", "base", &env::var("BOLT_TEST_ROOTFS").unwrap()],
        0,
    );
    job(
        &[
            "snapshot",
            "base",
            "seed",
            "/bin/sh",
            "-ec",
            "echo saved >/tmp/record; rm /etc/alpine-release; ln -s /tmp/record /etc/demo",
        ],
        0,
    );
    job(&["clone", "seed", "lab", "--count", "2"], 0);
    job(&["run","lab-1","/bin/sh","-ec","test \"$(cat /etc/demo)\" = saved; test ! -e /etc/alpine-release; echo local >/tmp/record"],0);
    job(
        &[
            "run",
            "lab-2",
            "/bin/sh",
            "-ec",
            "test \"$(cat /etc/demo)\" = saved",
        ],
        0,
    );
    job(
        &[
            "run",
            "base",
            "/bin/sh",
            "-ec",
            "test -s /etc/alpine-release; test ! -e /tmp/record",
        ],
        0,
    );
    job(
        &[
            "run",
            "--snapshot",
            "rejected",
            "seed",
            "/bin/sh",
            "-c",
            "exit 37",
        ],
        37,
    );
    job(&["clone", "base", "lab-2"], 125);
    job(&["snapshot", "seed", "base", "/bin/true"], 125);
    job(&["clone", "base", "../bad"], 125);
    assert!(!store.0.join("tags/rejected").exists());
    assert_eq!(fs::read_dir(store.0.join("images")).unwrap().count(), 2);
}

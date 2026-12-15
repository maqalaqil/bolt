//! Linux volume management and rootless, descriptor-based directory mounts.
use std::{
    env, fs,
    io::{Read, Write},
    os::unix::fs::{symlink, DirBuilderExt, PermissionsExt},
    path::PathBuf,
    process::{Command, Stdio},
};

struct Sandbox(PathBuf);

impl Sandbox {
    fn new(case: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-mount-{case}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    fn cli(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command.env("BOLT_HOME", self.0.join("store"));
        command
    }
    fn call(&self, args: &[&str], code: i32) -> String {
        let out = self.cli().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn local_volume_lifecycle() {
    let s = Sandbox::new("lifecycle");
    assert!(s.call(&["volume", "ls"], 0).is_empty());
    for name in ["z.cache", "dev_data", "dev_data"] {
        assert_eq!(s.call(&["volume", "create", name], 0), format!("{name}\n"));
    }
    assert_eq!(s.call(&["volume", "ls"], 0), "dev_data\nz.cache\n");
    let info: serde_json::Value =
        serde_json::from_str(&s.call(&["volume", "inspect", "dev_data"], 0)).unwrap();
    let path = s.0.join("store/volumes/dev_data");
    assert_eq!(info[0]["Name"], "dev_data");
    assert_eq!(
        info[0]["Mountpoint"],
        path.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    fs::write(path.join("data"), b"keep me").unwrap();
    s.call(&["volume", "rm", "dev_data"], 125);
    assert_eq!(fs::read(path.join("data")).unwrap(), b"keep me");
    s.call(&["volume", "rm", "z.cache"], 0);
    s.call(&["volume", "inspect", "z.cache"], 125);
    for name in ["..", "../escape", ".hidden", "a/b", ""] {
        s.call(&["volume", "create", name], 125);
    }
    symlink(&s.0, s.0.join("store/volumes/link")).unwrap();
    for action in ["inspect", "create", "rm"] {
        s.call(&["volume", action, "link"], 125);
    }
}

#[test]
fn volume_labels_survive_reuse_and_filter_across_cli_calls() {
    let s = Sandbox::new("volume-labels");
    assert_eq!(
        s.call(
            &[
                "volume",
                "create",
                "--label",
                "project=demo",
                "demo-cache",
                "--label=cache",
                "-l",
                "url=x=a+b&y=2",
            ],
            0,
        ),
        "demo-cache\n"
    );
    s.call(
        &["volume", "create", "--label", "project=other", "demo-cache"],
        0,
    );
    s.call(&["volume", "create", "--label", "project=demo", "data"], 0);
    s.call(&["volume", "create", "scratch"], 0);
    let info: serde_json::Value =
        serde_json::from_str(&s.call(&["volume", "inspect", "demo-cache"], 0)).unwrap();
    assert_eq!(
        info[0]["Labels"],
        serde_json::json!({"project":"demo","cache":"","url":"x=a+b&y=2"})
    );
    assert_eq!(
        s.call(&["volume", "ls", "--filter", "label=project"], 0),
        "data\ndemo-cache\n"
    );
    assert_eq!(
        s.call(
            &[
                "volume",
                "ls",
                "--filter=label=project=demo",
                "-f",
                "label=cache=",
                "--filter",
                "label=url=x=a+b&y=2",
            ],
            0,
        ),
        "demo-cache\n"
    );
    for condition in ["label=cache=true", "label=project=", "label=Project"] {
        assert!(s
            .call(&["volume", "ls", "--filter", condition], 0)
            .is_empty());
    }
    s.call(&["volume", "rm", "demo-cache"], 0);
    s.call(&["volume", "create", "demo-cache"], 0);
    assert!(s
        .call(&["volume", "ls", "--filter", "label=cache"], 0)
        .is_empty());
}

#[test]
fn invalid_volume_labels_and_filters_fail_before_output_or_creation() {
    let s = Sandbox::new("invalid-labels");
    s.call(&["volume", "create", "existing"], 0);
    for label in [
        "",
        "=bad",
        "a\nb",
        &"x".repeat(257),
        &format!("k={}", "\n".repeat(4096)),
    ] {
        s.call(&["volume", "create", "--label", label, "bad"], 125);
    }
    for args in [
        &["create", "--label", "key", "bad", "--label", "key="][..],
        &["create", "bad", "--label"],
        &["create", "--filter=project", "bad"],
        &["ls", "--filter", "label==value"],
        &["ls", "--filter=label="],
        &["ls", "--filter", "driver=local"],
        &["ls", "existing"],
    ] {
        assert!(s.call(&[&["volume"][..], args].concat(), 125).is_empty());
    }
    let labels: Vec<_> = (0..65).map(|i| format!("--label=k{i}")).collect();
    let mut args = vec!["volume", "create", "bad"];
    args.extend(labels.iter().map(String::as_str));
    s.call(&args, 125);
    assert_eq!(s.call(&["volume", "ls"], 0), "existing\n");
    args.pop();
    s.call(&args, 0);
    assert_eq!(s.call(&["volume", "ls", "-f", "label=k63"], 0), "bad\n");
}

#[test]
#[ignore = "BOLT_TEST_ROOTFS=/absolute/path/alpine.tgz on Linux with mount_setattr"]
fn bind_and_volume_isolation() {
    let s = Sandbox::new("jobs");
    let alpine = env::var("BOLT_TEST_ROOTFS").unwrap();
    s.call(&["import", "local", &alpine], 0);
    let host = s.0.join("project dir");
    fs::create_dir(&host).unwrap();
    fs::write(host.join("input"), b"hello").unwrap();
    let bind = format!("type=bind,src={},dst=/workspace,readonly", host.display());
    s.call(
        &[
            "run",
            "--mount",
            &bind,
            "-v",
            "results:/out/deep",
            "-w",
            "/workspace",
            "local",
            "/bin/sh",
            "-ec",
            r#"test "$(cat input)" = hello
           ! touch blocked || exit 1
           grep -q ' /workspace ro,nosuid,nodev' /proc/self/mountinfo
           cat input >/out/deep/data
           touch /tmp/scratch"#,
        ],
        0,
    );
    assert!(!host.join("blocked").exists());
    let writable = format!("{}:/copy:rw", host.display());
    s.call(
        &[
            "run",
            "--volume",
            &writable,
            "--mount=type=volume,src=results,dst=/saved,ro",
            "local",
            "/bin/sh",
            "-ec",
            "test ! -e /tmp/scratch; cp /saved/data /copy/output; ! touch /saved/new",
        ],
        0,
    );
    assert_eq!(fs::read(host.join("output")).unwrap(), b"hello");
    s.call(
        &[
            "run",
            "--read-only",
            "-v",
            "results:/tmp",
            "local",
            "/bin/sh",
            "-ec",
            "test -f /tmp/data; echo ok >/tmp/still-writable",
        ],
        0,
    );
    s.call(
        &[
            "run",
            "--read-only",
            "-v",
            "results:/missing",
            "local",
            "/bin/true",
        ],
        125,
    );
    s.call(
        &[
            "run",
            "local",
            "/bin/sh",
            "-ec",
            "test ! -e /missing; test ! -e /tmp/data",
        ],
        0,
    );
    assert!(s.0.join("store/volumes/results/still-writable").is_file());

    // A loopback session first enters another unprivileged user namespace.
    s.call(
        &[
            "run",
            "--network",
            "loopback",
            "--mount",
            &bind,
            "-v",
            "results:/saved",
            "local",
            "/bin/sh",
            "-ec",
            "cmp /workspace/input /saved/data; touch /saved/nested",
        ],
        0,
    );
    assert!(s.0.join("store/volumes/results/nested").is_file());

    let tag = fs::read_to_string(s.0.join("store/tags/local")).unwrap();
    let image = s.0.join("store/images").join(tag);
    symlink(&host, image.join("alias")).unwrap();
    symlink(&host, s.0.join("link")).unwrap();
    for invalid in [
        format!("{}:/alias/escape", host.display()),
        format!("{}:/etc/alpine-release", host.display()),
        format!("{}:/mnt", s.0.join("link").display()),
        format!("{}:/mnt", s.0.join("missing").display()),
        format!("{}:/mnt", host.join("input").display()),
        format!("{}:/mnt", s.0.display()),
        format!("{}:/mnt", image.display()),
        format!("{}:/mnt", s.0.join("store").display()),
    ] {
        s.call(&["run", "-v", &invalid, "local", "/bin/true"], 125);
    }
    assert!(!host.join("escape").exists());
    assert!(!s.0.join("missing").exists());
    s.call(
        &[
            "run",
            "--snapshot",
            "copy",
            "-v",
            "results:/out",
            "local",
            "/bin/true",
        ],
        125,
    );
    assert!(!s.0.join("store/tags/copy").exists());

    let mut child = s
        .cli()
        .args([
            "run",
            "-v",
            "leased:/mnt",
            "local",
            "/bin/sh",
            "-ec",
            "echo ok; read -r done",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = [0u8; 3];
    child.stdout.take().unwrap().read_exact(&mut ready).unwrap();
    assert_eq!(&ready, b"ok\n");
    s.call(&["volume", "rm", "leased"], 125);
    child.stdin.take().unwrap().write_all(b"done\n").unwrap();
    assert!(child.wait().unwrap().success());
    s.call(&["volume", "rm", "leased"], 0);
}

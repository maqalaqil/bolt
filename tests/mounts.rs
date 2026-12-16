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
    // Container users can enter a volume, other host users cannot reach it.
    let mode = |path: &std::path::Path| path.metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o755);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    // Data is deleted with its volume. A link in it does not lead further.
    let outside = s.0.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("precious"), b"keep me").unwrap();
    fs::create_dir_all(path.join("deep/locked")).unwrap();
    fs::write(path.join("deep/locked/data"), b"old").unwrap();
    symlink(&outside, path.join("deep/link")).unwrap();
    fs::set_permissions(path.join("deep/locked"), fs::Permissions::from_mode(0o0)).unwrap();
    assert!(s.call(&["volume", "rm", "missing", ".."], 125).is_empty());
    assert!(path.exists());
    assert_eq!(
        s.call(
            &["volume", "rm", "--force", "missing", "dev_data", "z.cache"],
            0
        ),
        "dev_data\nz.cache\n"
    );
    s.call(&["volume", "inspect", "z.cache"], 125);
    assert!(s.call(&["volume", "ls"], 0).is_empty());
    let trash = s.0.join("store/volume-trash");
    assert_eq!(fs::read_dir(trash).unwrap().count(), 0);
    assert_eq!(fs::read(outside.join("precious")).unwrap(), b"keep me");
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
            "/bin/sh",
            "-ec",
            "test -f /missing/data; ! touch /file",
        ],
        0,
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
    symlink(&host, s.0.join("link")).unwrap();
    for invalid in [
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

/// Run a script in a sandbox that has one host directory, `host`.
fn files(case: &str) -> (Sandbox, PathBuf) {
    let s = Sandbox::new(case);
    s.call(
        &["import", "local", &env::var("BOLT_TEST_ROOTFS").unwrap()],
        0,
    );
    let host = s.0.join("host");
    fs::create_dir(&host).unwrap();
    fs::write(host.join("input"), b"from the host\n").unwrap();
    (s, host)
}

#[test]
#[ignore = "BOLT_TEST_ROOTFS=/absolute/path/alpine.tgz on Linux with mount_setattr"]
fn single_files_are_mounted_over_existing_and_missing_targets() {
    let (s, host) = files("files");
    let input = host.join("input");
    let bind = |target: &str| format!("{}:{target}", input.display());
    let script = r#"
        for file in /etc/alpine-release /new/deep/file /etc/resolv.conf; do
            test "$(cat $file)" = 'from the host' || exit 1
        done
        ! echo x >/etc/alpine-release || exit 2
        ! rm /new/deep/file 2>/dev/null || exit 3
        echo 'from the job' >/new/deep/file"#;
    for network in ["none", "loopback"] {
        fs::write(&input, b"from the host\n").unwrap();
        s.call(
            &[
                "run",
                "--network",
                network,
                "-v",
                &bind("/etc/alpine-release:ro"),
                "--mount",
                &format!("type=bind,src={},dst=/new/deep/file", input.display()),
                "-v",
                &bind("/etc/resolv.conf"),
                "local",
                "/bin/sh",
                "-ec",
                script,
            ],
            0,
        );
        assert_eq!(fs::read(&input).unwrap(), b"from the job\n");
    }
    // The image keeps its own file, and a read-only root needs a target.
    s.call(
        &[
            "run",
            "--read-only",
            "-v",
            &bind("/etc/alpine-release"),
            "local",
            "/bin/grep",
            "-q",
            "from the job",
            "/etc/alpine-release",
        ],
        0,
    );
    s.call(
        &[
            "run",
            "local",
            "/bin/sh",
            "-c",
            "grep '^3' /etc/alpine-release && test ! -e /new",
        ],
        0,
    );
    // A directory and a file never replace each other.
    for invalid in [bind("/etc"), format!("{}:/etc/passwd", host.display())] {
        s.call(&["run", "-v", &invalid, "local", "/bin/true"], 125);
    }
}

#[test]
#[ignore = "BOLT_TEST_ROOTFS=/absolute/path/alpine.tgz on Linux with mount_setattr"]
fn mounts_nest_inside_other_mounts_in_any_order() {
    let (s, host) = files("nested");
    let outer = format!("{}:/data", host.display());
    let inner = format!("{}:/data/sub/file:ro", host.join("input").display());
    for mounts in [
        [outer.as_str(), "cache:/data/cache/", inner.as_str()],
        [inner.as_str(), "cache:/data/cache/", outer.as_str()],
    ] {
        s.call(
            &[
                "run",
                "-v",
                mounts[0],
                "-v",
                mounts[1],
                "-v",
                mounts[2],
                "local",
                "/bin/sh",
                "-ec",
                "cmp /data/input /data/sub/file; echo kept >/data/cache/file; ! echo x >/data/sub/file",
            ],
            0,
        );
    }
    assert_eq!(
        fs::read(s.0.join("store/volumes/cache/file")).unwrap(),
        b"kept\n"
    );
    // As in Docker, the outer directory receives empty mount points.
    assert_eq!(fs::read(host.join("sub/file")).unwrap(), b"");
    assert_eq!(fs::read_dir(host.join("cache")).unwrap().count(), 0);
    // Nothing can be created inside a read-only mount.
    s.call(
        &[
            "run",
            "-v",
            &format!("{outer}:ro"),
            "-v",
            "cache:/data/other",
            "local",
            "/bin/true",
        ],
        125,
    );
    assert!(!host.join("other").exists());
}

#[test]
#[ignore = "BOLT_TEST_ROOTFS=/absolute/path/alpine.tgz on Linux with mount_setattr"]
fn symlinks_in_targets_stay_inside_the_container() {
    let (s, host) = files("links");
    let secret = s.0.join("secret");
    fs::create_dir(&secret).unwrap();
    let tag = fs::read_to_string(s.0.join("store/tags/local")).unwrap();
    let image = s.0.join("store/images").join(tag.trim());
    symlink(&secret, image.join("absolute")).unwrap();
    symlink("../../../../../../../..", image.join("parent")).unwrap();
    symlink("/run", image.join("var/alias")).unwrap();
    symlink("/proc", image.join("kernel")).unwrap();
    symlink("/nowhere/file", image.join("dangling")).unwrap();
    // The same links inside a volume, which an earlier job could leave behind.
    let volume = s.0.join("store/volumes/planted");
    s.call(&["volume", "create", "planted"], 0);
    symlink(&secret, volume.join("absolute")).unwrap();
    symlink("../../../../../../../..", volume.join("parent")).unwrap();

    let input = host.join("input");
    let file = |target: &str| format!("{}:{target}", input.display());
    // An image link such as /var/run leads to the directory it names.
    s.call(
        &[
            "run",
            "-v",
            &file("/var/alias/app/socket"),
            "local",
            "/bin/grep",
            "-q",
            "from the host",
            "/run/app/socket",
        ],
        0,
    );
    for (target, seen) in [
        ("/parent/etc/motd", "/etc/motd"),
        ("/data/parent/etc/motd", "/etc/motd"),
    ] {
        s.call(
            &[
                "run",
                "-v",
                "planted:/data",
                "-v",
                &file(target),
                "local",
                "/bin/grep",
                "-q",
                "from the host",
                seen,
            ],
            0,
        );
    }
    // These name host paths that do not exist inside the container.
    for target in [
        "/absolute/file",
        "/data/absolute/file",
        "/kernel/file",
        "/dangling",
    ] {
        s.call(
            &[
                "run",
                "-v",
                "planted:/data",
                "-v",
                &file(target),
                "local",
                "/bin/true",
            ],
            125,
        );
    }
    assert_eq!(fs::read_dir(&secret).unwrap().count(), 0);
    assert!(!image.join("nowhere").exists());

    // Host paths keep refusing links, devices and anything in the store.
    symlink(&input, host.join("link")).unwrap();
    symlink(&host, s.0.join("folder")).unwrap();
    for source in [
        host.join("link"),
        s.0.join("folder/input"),
        host.join("input/below"),
        s.0.join("store/tags/local"),
        host.join("../store/tags/local"),
    ] {
        let bind = format!("{}:/mnt/file", source.display());
        s.call(&["run", "-v", &bind, "local", "/bin/true"], 125);
    }
}

#[test]
#[ignore = "BOLT_TEST_ROOTFS=/absolute/path/alpine.tgz on Linux with mount_setattr"]
fn sockets_and_replaced_files_follow_the_inode() {
    let (s, host) = files("inode");
    let socket = host.join("service.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    s.call(
        &[
            "run",
            "-v",
            &format!("{}:/run/service.sock", socket.display()),
            "local",
            "/usr/bin/test",
            "-S",
            "/run/service.sock",
        ],
        0,
    );
    let bind = format!("{}:/input", host.join("input").display());
    let mut child = s
        .cli()
        .args([
            "run",
            "-v",
            &bind,
            "local",
            "/bin/sh",
            "-ec",
            "echo ok; read -r go; cat /input",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = [0u8; 3];
    let mut output = child.stdout.take().unwrap();
    output.read_exact(&mut ready).unwrap();
    fs::write(host.join("next"), b"replaced\n").unwrap();
    fs::rename(host.join("next"), host.join("input")).unwrap();
    child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    let mut rest = String::new();
    output.read_to_string(&mut rest).unwrap();
    assert!(child.wait().unwrap().success());
    // Docker behaves the same way: the container keeps the old file.
    assert_eq!(rest, "from the host\n");
}

#[test]
#[ignore = "BOLT_TEST_ROOTFS=/absolute/path/alpine.tgz on Linux with mount_setattr"]
fn anonymous_volumes_last_as_long_as_their_job() {
    let (s, _) = files("anonymous");
    let script = "echo x >/data/file; echo x >/more/file; test -s /etc/apk/arch";
    for (command, code) in [(script, 0), ("echo x >/data/file; exit 7", 7)] {
        let options = &["run", "-v", "/data", "--mount", "dst=/more"][..];
        let rest = ["-v", "/etc/apk", "local", "/bin/sh", "-ec", command];
        s.call(&[options, &rest].concat(), code);
        assert!(s.call(&["volume", "ls"], 0).is_empty());
    }
    let pool = [
        "pool",
        "--size",
        "1",
        "--runs",
        "1",
        "-v",
        "/data",
        "local",
        "/bin/true",
    ];
    s.call(&pool, 125);
    assert!(s.call(&["volume", "ls"], 0).is_empty());
    let trash = s.0.join("store/volume-trash");
    assert_eq!(fs::read_dir(trash).unwrap().count(), 0);
}

#[test]
#[ignore = "BOLT_TEST_ROOTFS=/absolute/path/alpine.tgz on Linux with mount_setattr"]
fn memory_mounts_have_limits_and_private_targets() {
    let (s, _) = files("tmpfs");
    let run = |options: &[&str], script: &str, code| {
        let rest = ["local", "/bin/sh", "-ec", script];
        s.call(&[&["run"][..], options, &rest].concat(), code)
    };
    let script = "test $(stat -c %a:%u:%g /new) = 1777:0:0; test $(stat -c %a /etc/apk) = 755
        test -z \"$(ls /etc/apk)\"; echo x >/new/file; echo '#!/bin/sh' >/new/run; chmod +x /new/run
        ! /new/run 2>/dev/null; grep ' /new rw,nosuid,nodev,noexec,relatime ' /proc/self/mountinfo";
    run(&["--tmpfs", "/new", "--tmpfs=/etc/apk"], script, 0);
    run(
        &["--tmpfs", "/new:size=64k,exec,mode=700"],
        "cp /bin/true /new/run 2>/dev/null || cat /bin/busybox >/new/run && exit 1; test $(stat -c %a /new) = 700",
        0,
    );
    // Read-only ones, and volumes inside one that hides the image's folder.
    run(
        &[
            "--mount",
            "type=tmpfs,dst=/new,readonly",
            "-v",
            "data:/etc/apk/deep",
            "--tmpfs",
            "/etc/apk",
        ],
        "! touch /new/x 2>/dev/null; echo kept >/etc/apk/deep/file; touch /etc/apk/x",
        0,
    );
    // A read-only root still gets missing targets, and the image never does.
    let script = "! touch /x 2>/dev/null; ! mkdir /made/up/x 2>/dev/null; touch /made/up/here/file; cat /second/file";
    let options = [
        "--read-only",
        "--tmpfs",
        "/made/up/here",
        "-v",
        "data:/second:ro",
    ];
    assert_eq!(run(&options, script, 0), "kept\n");
    run(&["--read-only"], "! test -e /made && ! test -e /second", 0);
    run(
        &["--read-only", "--tmpfs", "/tmp"],
        "touch /tmp/x; ! touch /x 2>/dev/null",
        0,
    );
    // A link in the image is resolved inside the container.
    run(
        &["--tmpfs", "/var/run/app"],
        "stat -f -c %T /run/app | grep -q tmpfs || test -d /var/run/app",
        0,
    );
    for (options, message) in [
        (["--tmpfs", "/etc/passwd"], "onto a file"),
        (["--tmpfs", "/new:uid=4000000000"], "mapped identities"),
        (["--tmpfs", "/new:shared"], "unsupported tmpfs option"),
    ] {
        let out = s
            .cli()
            .arg("run")
            .args(options)
            .args(["local", "/bin/true"])
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            out.status.code() == Some(125) && error.contains(message),
            "{error}"
        );
    }
}

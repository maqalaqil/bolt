//! What a container finds in its filesystem beyond the image's own files, and
//! what it may do with them. Uses the Alpine fixture.
use std::{
    env, fs,
    io::{Cursor, Read},
    path::PathBuf,
    process::{Command, Output},
};

struct Store(PathBuf);

impl Store {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-filesystem-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let store = Self(path);
        let archive = env::var("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
        store.ok(&["import", "demo", &archive]);
        store
    }

    fn output(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", self.0.join("store"))
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.output(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn sh(&self, options: &[&str], script: &str) -> String {
        self.ok(&[&["run"], options, &["demo", "sh", "-ec", script]].concat())
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let path = self.0.to_str().unwrap().to_owned();
        self.output(&["unshare", "rm", "-rf", &path]);
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// An image with one program and its loader, as a multi-stage build from
/// scratch would produce. It has no /bin, /dev, /etc, /proc, /sys or /tmp.
fn minimal_image(path: &PathBuf) {
    let source = fs::read(env::var_os("BOLT_TEST_ROOTFS").unwrap()).unwrap();
    let input: Box<dyn Read> = if source.starts_with(&[0x1f, 0x8b]) {
        Box::new(flate2::read::MultiGzDecoder::new(&source[..]))
    } else {
        Box::new(Cursor::new(source))
    };
    let mut output = tar::Builder::new(fs::File::create(path).unwrap());
    for entry in tar::Archive::new(input).entries().unwrap() {
        let mut entry = entry.unwrap();
        let name = entry.path().unwrap().to_string_lossy().into_owned();
        let target = match name.trim_start_matches("./") {
            "bin/busybox" => "busybox".to_owned(),
            name if name.starts_with("lib/ld-musl") => name.to_owned(),
            _ => continue,
        };
        let mut header = tar::Header::new_gnu();
        header.set_uid(0);
        header.set_gid(0);
        header.set_mode(0o755);
        header.set_size(entry.size());
        output.append_data(&mut header, target, &mut entry).unwrap();
    }
    output.finish().unwrap();
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn an_image_built_from_scratch_gets_its_mount_points() {
    let store = Store::new("minimal");
    let archive = store.0.join("minimal.tar");
    minimal_image(&archive);
    store.ok(&["import", "minimal", archive.to_str().unwrap()]);
    let script = "set -e
        /busybox test -d /proc/self/fd
        /busybox test -d /sys/devices
        /busybox test -c /dev/null
        /busybox test ! -e /bin
        /busybox test ! -e /tmp
        /busybox echo ready";
    for options in [
        &[][..],
        &["--read-only"],
        &["--network", "loopback"],
        &["--network", "loopback", "--read-only"],
    ] {
        let args = [
            &["run"],
            options,
            &["minimal", "/busybox", "sh", "-c", script],
        ]
        .concat();
        assert_eq!(store.ok(&args), "ready\n", "{options:?}");
    }
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn an_image_archive_is_not_mistaken_for_a_root_filesystem() {
    let store = Store::new("archive");
    let path = store.0.join("saved.tar");
    let mut archive = tar::Builder::new(fs::File::create(&path).unwrap());
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o644);
    header.set_size(2);
    archive
        .append_data(&mut header, "manifest.json", &b"[]"[..])
        .unwrap();
    archive.finish().unwrap();
    let output = store.output(&["import", "saved", path.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(125));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("bolt pull docker-archive:"), "{error}");
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn writes_are_limited_only_on_request() {
    let store = Store::new("limit");
    let write = "dd if=/dev/zero of=/big bs=1M count=160 2>/dev/null && stat -c %s /big";
    assert_eq!(store.sh(&[], write), "167772160\n");
    let args = ["run", "--scratch-mb", "16", "demo", "sh", "-c", write];
    let limited = store.output(&args);
    assert!(!limited.status.success(), "{limited:?}");
    let left = fs::read_dir(store.0.join("store/scratch")).map_or(0, Iterator::count);
    assert_eq!(left, 0, "a finished job left its writable layer behind");
}

// On kernels before 6.6 this failed with an I/O error, because the writable
// layer could not record that a directory of the image is gone.
#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn directories_of_the_image_can_be_replaced() {
    let store = Store::new("replace");
    let script = "
        rm -rf /etc/apk
        test ! -e /etc/apk
        mkdir /etc/apk
        test -z \"$(ls -A /etc/apk)\"
        mv /usr/share /usr/moved
        test -e /usr/moved && test ! -e /usr/share
        echo replaced";
    assert_eq!(store.sh(&[], script), "replaced\n");
    // Detached containers and snapshots use other launch paths.
    store.ok(&["run", "-d", "--name", "app", "demo", "sleep", "60"]);
    let exec = ["exec", "app", "sh", "-ec", script];
    assert_eq!(store.ok(&exec), "replaced\n");
    store.ok(&["stop", "-t", "0", "app"]);
    store.ok(&["snapshot", "demo", "copy", "sh", "-ec", script]);
    let copy = ["run", "copy", "sh", "-c", "test ! -e /usr/share; echo $?"];
    assert_eq!(store.ok(&copy), "0\n");
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn connected_containers_resolve_localhost_and_their_own_name() {
    let store = Store::new("hosts");
    let script = "
        grep -Eq '^127.0.0.1[[:space:]]localhost$' /etc/hosts
        grep -Eq '^::1[[:space:]]localhost ' /etc/hosts
        test \"$(cat /etc/hostname)\" = web
        ping -c 1 -W 2 web >/dev/null
        getent hosts web | cut -d' ' -f1";
    for options in [&[][..], &["--read-only"]] {
        let options = [&["--network", "loopback", "--hostname", "web"], options].concat();
        assert_eq!(store.sh(&options, script), "127.0.0.1\n", "{options:?}");
    }
    let writable = "echo 10.0.0.9 other >>/etc/hosts; getent hosts other | cut -d' ' -f1";
    let options = ["--network", "loopback"];
    assert_eq!(store.sh(&options, writable), "10.0.0.9\n");
    // The next container starts with fresh files.
    assert_eq!(
        store.sh(&options, "grep -c other /etc/hosts || true"),
        "0\n"
    );
    // A volume over /etc provides its own files, here none.
    store.ok(&["volume", "create", "conf"]);
    let options = ["--network", "loopback", "-v", "conf:/etc:nocopy"];
    assert_eq!(store.sh(&options, "ls -A /etc | wc -l"), "0\n");
}

#[test]
#[ignore = "requires Linux namespaces and BOLT_TEST_ROOTFS"]
fn every_user_can_use_shared_memory() {
    let store = Store::new("shm");
    let script = "stat -c %a /dev/shm; echo shared >/dev/shm/file; cat /dev/shm/file";
    for options in [&[][..], &["--read-only"]] {
        assert_eq!(store.sh(options, script), "1777\nshared\n");
    }
}

/// Unmounting a normal overlay writes the whole disk back. Next to a large
/// build or copy, every short job would take seconds to end.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_job_does_not_wait_for_the_disk_when_it_ends() {
    let store = Store::new("volatile");
    let mounts = store.ok(&["run", "demo", "cat", "/proc/mounts"]);
    let root = mounts.lines().find(|line| line.contains(" / ")).unwrap();
    assert!(
        root.contains(",volatile") || root.contains("upperdir=launch/"),
        "{root}"
    );
}

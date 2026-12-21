//! Tests for offline registration and real, optional archive materialization.
use std::{
    fs,
    os::unix::fs::{symlink, DirBuilderExt},
    path::PathBuf,
    process::{Command, Output, Stdio},
};

struct Store(PathBuf);
impl Store {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bolt-pull-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bolt"));
        cmd.env("BOLT_HOME", &self.0);
        cmd
    }
    fn archive(&self, name: &str) -> PathBuf {
        let input = self.0.join("input");
        for directory in ["bin", "tmp", "dev", "proc"] {
            fs::create_dir_all(input.join(directory)).unwrap();
        }
        fs::write(input.join("marker"), name).unwrap();
        let archive = self.0.join(format!("{name}.tar"));
        let mut builder = tar::Builder::new(fs::File::create(&archive).unwrap());
        builder.append_dir_all(".", &input).unwrap();
        builder.finish().unwrap();
        archive
    }

    fn check_skipped(&self) {
        let result = self
            .cli()
            .args(["import", "--if-absent", "test"])
            .arg(self.0.join("missing.tar"))
            .output()
            .unwrap();
        assert_eq!(
            result.stdout, b"test already exists, skipping import\n",
            "{result:?}"
        );
        ok(result);
    }
}
impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn ok(out: Output) {
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn pending_pull_is_offline_and_manual_import_wins() {
    let store = Store::new("deferred");
    let deferred = ["pull", "--lazy", "example.invalid/test:v1", "test"];
    ok(store.cli().env("PATH", "").args(deferred).output().unwrap());
    let pending = store.0.join("pending/test");
    assert!(pending.exists());
    let source = fs::read(&pending).unwrap();
    store.check_skipped();
    assert_eq!(fs::read(&pending).unwrap(), source);
    assert!(!store.0.join("tags/test").exists());
    let out = store
        .cli()
        .env("PATH", "")
        .args(["run", "test", "/bin/true"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(pending.exists());
    let archive = store.archive("layer");
    ok(store
        .cli()
        .args(["import", "test"])
        .arg(&archive)
        .output()
        .unwrap());
    assert!(!pending.exists());
    assert!(store.0.join("tags/test").exists());
    assert!(!store
        .cli()
        .args(deferred)
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
fn full_image_names_work_in_every_native_command() {
    let store = Store::new("names");
    let archive = store.archive("layer");
    let bolt = |args: &[&str]| {
        let out = store.cli().env("PATH", "").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let name = "registry.example:5000/team/app:v1";
    bolt(&["import", name, archive.to_str().unwrap()]);
    bolt(&["tag", name, "docker.io/library/web:latest"]);
    bolt(&["clone", "web", "team/copy", "--count", "2"]);
    let listed = bolt(&["images"]);
    let names: Vec<_> = listed
        .lines()
        .map(|l| l.split(' ').next().unwrap())
        .collect();
    assert_eq!(names, [name, "team/copy-1", "team/copy-2", "web:latest"]);
    let details: serde_json::Value =
        serde_json::from_str(&bolt(&["image", "inspect", "docker.io/library/web"])).unwrap();
    assert_eq!(details["RepoTags"], serde_json::json!(["web:latest"]));
    // A deferred pull is found under the same spellings, and wins over a
    // different image with the implied tag.
    bolt(&[
        "pull",
        "--lazy",
        "example.invalid/a",
        "docker.io/team/later",
    ]);
    let check = store
        .cli()
        .args(["image", "check", "team/later"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&check.stdout).contains("pending_pull"));
    for args in [
        ["tag", "web", "app@sha256:aa"],
        ["tag", "web", "team//app"],
        ["tag", "web", "../app"],
        ["tag", "web", "registry.example:5000/team/app:v1"],
        ["import", "Team App", "missing.tar"],
    ] {
        let out = store.cli().args(args).output().unwrap();
        assert!(!out.status.success(), "{args:?}");
    }
}

#[test]
fn concurrent_first_imports_publish_one_image_and_allow_explicit_replacement() {
    let store = Store::new("first-boot");
    let archives = [store.archive("first"), store.archive("second")];
    let jobs = archives.each_ref().map(|archive| {
        store
            .cli()
            .args(["import", "--if-absent", "test"])
            .arg(archive)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    });
    let results = jobs.map(|job| {
        let output = job.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    });
    let tag = store.0.join("tags/test");
    let digest = fs::read_to_string(&tag).unwrap();
    let winner = results
        .iter()
        .position(|s| s == &format!("test sha256:{digest}\n"))
        .unwrap();
    let other = 1 - winner;
    assert_eq!(results[other], "test already exists, skipping import\n");
    assert_eq!(fs::read_dir(store.0.join("images")).unwrap().count(), 1);
    store.check_skipped();
    assert_eq!(fs::read_to_string(&tag).unwrap(), digest);
    ok(store
        .cli()
        .args(["import", "test"])
        .arg(&archives[other])
        .output()
        .unwrap());
    assert_ne!(fs::read_to_string(tag).unwrap(), digest);
}

#[test]
fn starter_repairs_only_the_matching_import_without_replacing_the_tag() {
    use std::os::unix::fs::MetadataExt;
    let store = Store::new("seed");
    let original = store.archive("original");
    let other = store.archive("other");
    let seed = |path: &std::path::Path| {
        ok(store
            .cli()
            .args(["__seed", "test"])
            .arg(path)
            .output()
            .unwrap());
    };
    seed(&original);
    let tag = store.0.join("tags/test");
    let digest = fs::read_to_string(&tag).unwrap();
    let inode = fs::metadata(&tag).unwrap().ino();
    let owners = store.0.join("owners").join(&digest);
    let marker = owners.with_extension("applied");
    let records = fs::read(&owners).unwrap();
    let pending = store.0.join("pending/test");
    fs::remove_file(&owners).unwrap();
    symlink("stale", &marker).unwrap();
    store.check_skipped();
    seed(&other);
    assert!(!owners.exists());
    fs::write(&pending, "example.invalid/pending").unwrap();
    seed(&original);
    assert!(!owners.exists());
    assert_eq!(
        fs::read_to_string(&pending).unwrap(),
        "example.invalid/pending"
    );
    fs::remove_file(pending).unwrap();
    seed(&original);
    assert_eq!(fs::read(&owners).unwrap(), records);
    assert!(!marker.is_symlink());
    seed(&store.0.join("unneeded.tar"));
    assert_eq!(fs::metadata(&tag).unwrap().ino(), inode);
    assert_eq!(fs::read_to_string(&tag).unwrap(), digest);
    assert_eq!(
        fs::read_to_string(store.0.join("images").join(&digest).join("marker")).unwrap(),
        "original"
    );
}

#[test]
fn first_import_never_follows_or_replaces_a_dangling_reference() {
    let store = Store::new("links");
    for directory in ["tags", "pending"] {
        let path = store.0.join(directory).join("test");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink("missing", &path).unwrap();
        store.check_skipped();
        ok(store
            .cli()
            .args(["__seed", "test", "missing.tar"])
            .output()
            .unwrap());
        assert_eq!(fs::read_link(&path).unwrap(), PathBuf::from("missing"));
        fs::remove_file(path).unwrap();
    }
    assert!(!store.0.join("images").exists());
}

#[test]
#[ignore = "Set BOLT_TEST_DOCKER_ARCHIVE to the Alpine benchmark docker save tar"]
fn local_save_materializes_once_for_concurrent_jobs() {
    let store = Store::new("archive");
    let path = std::env::var_os("BOLT_TEST_DOCKER_ARCHIVE").expect("set BOLT_TEST_DOCKER_ARCHIVE");
    let copy = store.0.join("trusted image.tar");
    fs::copy(path, &copy).unwrap();
    let source = format!("docker-archive:{}", copy.display());
    ok(store
        .cli()
        .args(["pull", "--lazy", &source, "alpine"])
        .output()
        .unwrap());
    let mut jobs = [0, 1].map(|_| {
        store
            .cli()
            .args([
                "run",
                "alpine",
                "/bin/sh",
                "-ec",
                "test -s /etc/alpine-release",
            ])
            .spawn()
            .unwrap()
    });
    for job in &mut jobs {
        assert!(job.wait().unwrap().success());
    }
    assert_eq!(fs::read_dir(store.0.join("images")).unwrap().count(), 1);
    assert!(!store.0.join("pending/alpine").exists());
    fs::remove_file(&copy).unwrap();
    ok(store
        .cli()
        .env("PATH", "")
        .args(["run", "alpine", "/bin/true"])
        .output()
        .unwrap());
}

#[test]
fn reject_invalid_jobs_before_a_cold_pull() {
    let store = Store::new("invalid");
    fs::create_dir(store.0.join("pending")).unwrap();
    fs::write(store.0.join("pending/test"), "docker-archive:").unwrap();
    for args in [
        &["run", "--cpus", "0.0001", "test", "/bin/true"][..],
        &["pool", "--memory-mb", "8796093022208", "test", "/bin/true"],
        &["run", "--pids-limit", "2147483648", "test", "/bin/true"],
        &["snapshot", "--read-only", "target", "test", "/bin/true"],
        &["clone", "test", &"a".repeat(254), "--count", "2"],
        &["run", "test", ""],
    ] {
        let out = store.cli().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(125), "{args:?}: {out:?}");
        assert!(
            !store.0.join("pull-locks/test").exists(),
            "invalid request attempted a pull: {args:?}"
        );
    }
}

#[test]
fn image_check_reports_offline_startup_blockers() {
    use serde_json::{json, Value};
    let store = Store::new("image-check");
    let run = |args: &[&str], code: i32| {
        let out = store.cli().env("PATH", "").args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    run(
        &["import", "raw", store.archive("raw").to_str().unwrap()],
        0,
    );
    run(
        &["pull", "--lazy", "example.invalid/private:v1", "later"],
        0,
    );
    let pull_lock = store.0.join("pull-locks/later");
    fs::remove_file(&pull_lock).unwrap();
    let tags = store.0.join("tags");
    let digest = fs::read_to_string(tags.join("raw")).unwrap();
    for (tag, user, entrypoint, cmd) in [
        ("ready", "root:0", json!([]), json!(["hidden-command"])),
        (
            "worker",
            "service:900",
            json!(["hidden-command"]),
            json!([]),
        ),
        ("empty", "service", json!([]), json!([])),
    ] {
        let record = json!({
            "version": 1, "rootfs": digest,
            "config": {
                "Entrypoint": entrypoint, "Cmd": cmd, "User": user,
                "Env": ["SECRET=never-print"], "WorkingDir": "/tmp"
            }
        });
        fs::write(tags.join(tag), record.to_string()).unwrap();
    }
    fs::write(tags.join("broken"), "invalid").unwrap();
    symlink("ready", tags.join("link")).unwrap();
    let ready: Value = serde_json::from_str(&run(&["image", "check", "ready"], 0)).unwrap();
    let inspect: Value = serde_json::from_str(&run(&["image", "inspect", "ready"], 0)).unwrap();
    assert_eq!(
        ready,
        json!([{
            "tag": "ready", "user": "root:0", "id": inspect["Id"],
            "has_default_command": true, "issues": []
        }])
    );
    let output = run(
        &[
            "image", "check", "worker", "empty", "raw", "later", "missing", "broken", "link",
            "ready",
        ],
        1,
    );
    for secret in ["never-print", "hidden-command", "example.invalid"] {
        assert!(!output.contains(secret));
    }
    let checks: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(checks[0]["user"], "service:900");
    assert_eq!(checks[0]["has_default_command"], true);
    assert_eq!(checks[0]["issues"], json!(["unsupported_user"]));
    assert_eq!(
        checks[1]["issues"],
        json!(["unsupported_user", "command_required"])
    );
    assert_eq!(
        checks[2],
        json!({
            "tag": "raw", "user": null, "id": format!("sha256:{digest}"),
            "has_default_command": false, "issues": ["command_required"]
        })
    );
    assert_eq!(
        checks[3],
        json!({
            "tag": "later", "user": null, "id": null,
            "has_default_command": null, "issues": ["pending_pull"]
        })
    );
    assert_eq!(checks[4]["issues"], json!(["missing_tag"]));
    for i in [5, 6] {
        assert_eq!(checks[i]["issues"], json!(["invalid_reference"]));
    }
    assert_eq!(checks[7], ready[0]);
    assert!(!pull_lock.exists(), "preflight attempted a download");
    assert!(store.0.join("pending/later").is_file());
    assert!(!tags.join("later").exists());
    assert!(run(&["image", "check"], 125).is_empty());
    assert!(run(&["image", "check", "ready", "../bad"], 125).is_empty());
    let refused = store
        .cli()
        .args(["run", "--entrypoint", "/bin/sh", "worker"])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(125));
    // An unmapped host refuses the identity before it can look up the name.
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(
        error.contains("unable to find user") || error.contains("subordinate"),
        "{error}"
    );
}

#[test]
fn local_aliases_pin_the_image_record_and_never_pull() {
    let store = Store::new("local-aliases");
    let run = |args: &[&str], code: i32| {
        let out = store.cli().env("PATH", "").args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let first = store.archive("original");
    run(&["import", "app:v1", first.to_str().unwrap()], 0);
    let file = store.0.join("tags/app:v1");
    let digest = fs::read_to_string(&file).unwrap();
    let record = serde_json::json!({
        "version": 1, "rootfs": digest,
        "config": {
            "Entrypoint": ["/bin/sh"], "Cmd": ["-ec", "echo ready"],
            "Env": ["MODE=one"], "WorkingDir": "/tmp", "User": "0"
        }
    });
    fs::write(&file, record.to_string()).unwrap();
    let inspect = |tag| {
        serde_json::from_str::<serde_json::Value>(&run(&["image", "inspect", tag], 0)).unwrap()
    };
    let source = inspect("app:v1");
    let id = source["Id"].as_str().unwrap();
    assert_eq!(
        run(&["image", "tag", "app:v1", "app:demo"], 0),
        format!("app:demo {id}\n")
    );
    run(&["tag", "app:demo", "app:stable"], 0);
    assert_eq!(fs::read_dir(store.0.join("images")).unwrap().count(), 1);
    let listed = run(&["image", "ls"], 0);
    assert_eq!(listed, run(&["images"], 0));
    assert_eq!(
        listed,
        format!("app:demo {id}\napp:stable {id}\napp:v1 {id}\n")
    );

    run(
        &["import", "app:v1", store.archive("new").to_str().unwrap()],
        0,
    );
    assert_ne!(inspect("app:v1")["Id"], id);
    run(&["tag", "app:v1", "app:demo"], 125);
    let mut alias = inspect("app:demo");
    assert_eq!(alias["RepoTags"], serde_json::json!(["app:demo"]));
    alias["RepoTags"] = source["RepoTags"].clone();
    assert_eq!(alias, source);

    run(&["pull", "--lazy", "example.invalid/app:v2", "later"], 0);
    run(&["tag", "app:v1", "later"], 125);
    run(&["tag", "later", "unused"], 125);
    assert_eq!(
        fs::read_to_string(store.0.join("pending/later")).unwrap(),
        "example.invalid/app:v2"
    );
    assert!(!store.0.join("tags/later").exists());
    assert!(!store.0.join("tags/unused").exists());
    for args in [
        &["image", "ls", "extra"][..],
        &["tag", "app:v1", "../invalid"],
        &["tag", "app:v1", "unused", "extra"],
        &["image", "tag", "app:v1"],
    ] {
        run(args, 125);
    }
    for dir in ["pending", "tags"] {
        let path = store.0.join(dir).join("unused");
        symlink("missing", &path).unwrap();
        run(&["tag", "app:v1", "unused"], 125);
        assert_eq!(fs::read_link(&path).unwrap(), PathBuf::from("missing"));
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn concurrent_tag_writers_publish_one_complete_reference() {
    let store = Store::new("tag-race");
    let sources = ["first", "second"];
    for name in sources {
        ok(store
            .cli()
            .args(["import", name])
            .arg(store.archive(name))
            .output()
            .unwrap());
    }
    let jobs = sources.map(|source| {
        store
            .cli()
            .args(["tag", source, "winner"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    let outputs = jobs.map(|child| child.wait_with_output().unwrap());
    let published = outputs.iter().position(|o| o.status.success()).unwrap();
    assert_eq!(outputs[1 - published].status.code(), Some(125));
    let expected = fs::read_to_string(store.0.join("tags").join(sources[published])).unwrap();
    assert_eq!(
        fs::read_to_string(store.0.join("tags/winner")).unwrap(),
        expected
    );
    assert_eq!(
        outputs[published].stdout,
        format!("winner sha256:{expected}\n").as_bytes()
    );
}

#[test]
#[ignore = "requires Linux user namespaces and a delegated UID/GID range"]
fn mapped_users_keep_archive_permissions_and_exec_identity() {
    if std::env::var("BOLT_TEST_USERMAP").as_deref() != Ok("1") {
        return;
    }
    use std::{io::Read, os::unix::fs::MetadataExt};
    let store = Store::new("mapped-user");
    let source = fs::read(std::env::var_os("BOLT_TEST_ROOTFS").unwrap()).unwrap();
    let input: Box<dyn Read> = if source.starts_with(&[0x1f, 0x8b]) {
        Box::new(flate2::read::MultiGzDecoder::new(&source[..]))
    } else {
        Box::new(&source[..])
    };
    let archive = store.0.join("users.tar");
    let mut builder = tar::Builder::new(fs::File::create(&archive).unwrap());
    for entry in tar::Archive::new(input).entries().unwrap() {
        let mut entry = entry.unwrap();
        builder.append(&entry.header().clone(), &mut entry).unwrap();
    }
    for (name, uid, gid, mode) in [
        ("owner-only", 1001, 1002, 0o600),
        ("group-only", 0, 1002, 0o640),
        ("root-only", 0, 0, 0o600),
    ] {
        let mut h = tar::Header::new_gnu();
        h.set_uid(uid);
        h.set_gid(gid);
        h.set_mode(mode);
        h.set_size(3);
        h.set_mtime(1);
        builder.append_data(&mut h, name, &b"yes"[..]).unwrap();
    }
    builder.finish().unwrap();
    drop(builder);
    let run = |args: &[&str], code: i32| {
        let out = store.cli().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    run(&["import", "demo", archive.to_str().unwrap()], 0);
    let project = store.0.join("mapped.yaml");
    fs::write(
        &project,
        r#"services:
  check:
    image: demo
    network_mode: none
    user: "1001:1002"
    group_add: [audio, 1234]
    command: [sh, -ec, 'id -u && id -g && id -G && cat /owner-only']
"#,
    )
    .unwrap();
    assert_eq!(
        run(&["compose", "-f", project.to_str().unwrap(), "up"], 0),
        "1001\n1002\n1002 18 1234\nyes"
    );
    // Both services share the mapped namespace, with different identities.
    fs::write(
        &project,
        r#"networks:
  default:
    internal: true
services:
  init:
    image: demo
    network_mode: none
    user: "1001:1002"
    command: [cat, /owner-only]
  web:
    image: demo
    user: "1001:1002"
    depends_on: [init]
    read_only: true
    command: [sh, -ec, 'while true; do cat /owner-only | nc -l -p 8080; done']
  client:
    image: demo
    user: "1003:1004"
    depends_on: [web]
    read_only: true
    command:
      - sh
      - -ec
      - |
        test "$$(id -u):$$(id -g)" = 1003:1004
        test ! -r /owner-only
        for i in 1 2 3 4 5; do
          if nc -w 2 web 8080 </dev/null; then exit 0; fi
          sleep 1
        done
        exit 1
"#,
    )
    .unwrap();
    let output = run(
        &[
            "compose",
            "-f",
            project.to_str().unwrap(),
            "up",
            "--exit-code-from",
            "client",
        ],
        0,
    );
    assert_eq!(output, "yesyes");
    assert_eq!(
        run(
            &[
                "run",
                "--network",
                "loopback",
                "--user",
                "1001:1002",
                "demo",
                "id",
                "-u"
            ],
            0
        ),
        "1001\n"
    );
    let digest = fs::read_to_string(store.0.join("tags/demo")).unwrap();
    let lower = store.0.join("images").join(&digest).join("owner-only");
    assert_eq!(
        run(&["run", "demo", "stat", "-c", "%u:%g %a", "/owner-only"], 0),
        "1001:1002 600\n"
    );
    // The first launch moved the file to the delegated range. Later ones share it.
    let original = lower.metadata().unwrap();
    let check = r#"
        test "$(id -u)" = 1001
        test "$(id -g)" = 1002
        test "$(id -G)" = 1002
        test "$(cat /owner-only)" = yes
        test "$(cat /group-only)" = yes
        test "$(stat -c %u:%g /owner-only)" = 1001:1002
        test "$(stat -c %u:%g /root-only)" = 0:0
        ! cat /root-only >/dev/null 2>&1 || exit 30
        grep -q '^CapEff:[[:space:]]*0000000000000000$' /proc/self/status
        echo verified
    "#;
    assert_eq!(
        run(&["run", "-u", "1001:1002", "demo", "sh", "-ec", check], 0),
        "verified\n"
    );
    let config = serde_json::json!({
        "version": 1, "rootfs": digest, "config": {
            "Entrypoint": [], "Cmd": ["sh", "-ec", check],
            "User": "1001:1002", "WorkingDir": "/", "Env": []
        }
    });
    fs::write(store.0.join("tags/app"), config.to_string()).unwrap();
    assert_eq!(run(&["run", "--read-only", "app"], 0), "verified\n");
    run(
        &[
            "run",
            "-d",
            "--network",
            "bridge",
            "--name",
            "worker",
            "app",
            "sleep",
            "60",
        ],
        0,
    );
    let exec = store
        .cli()
        .args(["exec", "worker", "sh", "-ec", check])
        .output()
        .unwrap();
    run(&["stop", "-t", "0", "worker"], 0);
    assert!(exec.status.success(), "{exec:?}");
    assert_eq!(exec.stdout, b"verified\n");
    let after = lower.metadata().unwrap();
    assert_eq!(
        (original.uid(), original.gid(), original.mode()),
        (after.uid(), after.gid(), after.mode())
    );
    assert_eq!(run(&["unshare", "cat", lower.to_str().unwrap()], 0), "yes");
    let owners = store.0.join("owners");
    fs::remove_file(owners.join(&digest)).unwrap();
    assert_eq!(run(&["run", "app"], 0), "verified\n");
    fs::remove_file(owners.join(format!("{digest}.applied"))).unwrap();
    run(&["run", "app"], 125);
    run(&["import", "demo", archive.to_str().unwrap()], 0);
    assert_eq!(run(&["run", "app"], 0), "verified\n");
}

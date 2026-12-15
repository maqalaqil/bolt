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
fn first_import_never_follows_or_replaces_a_dangling_reference() {
    let store = Store::new("links");
    for directory in ["tags", "pending"] {
        let path = store.0.join(directory).join("test");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink("missing", &path).unwrap();
        store.check_skipped();
        assert_eq!(fs::read_link(&path).unwrap(), PathBuf::from("missing"));
        fs::remove_file(path).unwrap();
    }
    assert!(!store.0.join("images").exists());
}

#[test]
#[ignore = "Set BOLT_TEST_DOCKER_ARCHIVE to the Alpine benchmark docker save tar, with crane on PATH"]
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
        &["clone", "test", &"a".repeat(128), "--count", "2"],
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

//! Projects that another version, or a Compose file elsewhere, started.
//! Set BOLT_TEST_PREVIOUS to a dev.18 binary to start the first project with
//! it. Otherwise the test gives a running project the state dev.18 leaves.
#![cfg(target_os = "linux")]
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, Instant, SystemTime},
};

/// dev.18 does not know `name`, so the directory names this project.
const YAML: &str = r#"services:
  job:
    image: demo
    command: [sh, -c, "echo start >> /data/starts; echo ready; exec sleep 300"]
    restart: always
    volumes: ["data:/data"]
volumes: {data: {}}
"#;

struct Store(PathBuf);

impl Drop for Store {
    fn drop(&mut self) {
        // A failed test must not leave a supervisor behind.
        for dir in ["a", "b", "c"] {
            if self.0.join(dir).exists() {
                let _ = self.compose(dir, &["-p", "same", "down"]);
                let _ = self.compose(dir, &["down"]);
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Store {
    fn new() -> Self {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let name = format!(
            "bolt-upgrade-{}-{}",
            std::process::id(),
            now.unwrap().as_nanos()
        );
        let path = env::temp_dir().canonicalize().unwrap().join(name);
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let store = Self(path);
        for dir in ["a", "b"] {
            fs::create_dir(store.0.join(dir)).unwrap();
            fs::write(store.0.join(dir).join("compose.yaml"), YAML).unwrap();
        }
        let rootfs = env::var("BOLT_TEST_ROOTFS").unwrap();
        store.ok("a", &["import", "demo", &rootfs]);
        store
    }

    fn bolt(&self, dir: &str, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command.current_dir(self.0.join(dir)).args(args);
        command.env("BOLT_HOME", self.0.join("store"));
        command.env_remove("COMPOSE_PROJECT_NAME");
        command
    }

    fn ok(&self, dir: &str, args: &[&str]) -> String {
        let out = self.bolt(dir, args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn compose(&self, dir: &str, args: &[&str]) -> Output {
        let command = &mut self.bolt(dir, &["compose"]);
        command.args(args).output().unwrap()
    }

    fn refused(&self, dir: &str, args: &[&str], reason: &str) {
        let out = self.compose(dir, args);
        let error = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(125), "{args:?}: {error}");
        assert!(error.contains(reason), "{args:?}: {error}");
    }

    /// How often the service started on this volume.
    fn starts(&self, volume: &str, expected: usize) {
        let file = self.0.join("store/volumes").join(volume).join("starts");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let count = fs::read_to_string(&file).map_or(0, |text| text.lines().count());
            if count >= expected || Instant::now() > deadline {
                assert_eq!(count, expected, "{volume}");
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Start the project in `a` like dev.18, under a key made from its path.
    fn start_previous(&self, old: &str) {
        let args = ["compose", "up", "-d"];
        if let Some(previous) = env::var_os("BOLT_TEST_PREVIOUS") {
            let mut command = Command::new(previous);
            command.current_dir(self.0.join("a")).args(args);
            let command = command.env("BOLT_HOME", self.0.join("store"));
            assert!(command.status().unwrap().success());
            return;
        }
        let volume = format!("{old}_data");
        if !self.0.join("store/volumes").join(&volume).exists() {
            self.ok("a", &["volume", "create", &volume]);
        }
        self.ok("a", &args);
        let services = self.0.join("store/services");
        fs::remove_file(services.join("compose-a/source")).unwrap();
        fs::rename(services.join("compose-a"), services.join(old)).unwrap();
    }
}

fn old_key(file: &Path) -> String {
    let hash = format!("{:x}", Sha256::digest(file.to_str().unwrap().as_bytes()));
    format!("compose-{}", &hash[..20])
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn a_project_from_an_earlier_version_stays_under_control() {
    let store = Store::new();
    let old = old_key(&store.0.join("a/compose.yaml"));
    let volume = format!("{old}_data");
    store.start_previous(&old);
    store.starts(&volume, 1);

    // No form of up may start a second copy on the same volume.
    let reason = "earlier version of Bolt still runs this project";
    for up in [
        &["up", "-d"][..],
        &["up"],
        &["up", "--wait"],
        &["-p", "other", "up", "-d"],
    ] {
        store.refused("a", up, reason);
    }
    store.refused("a", &["-p", "a", "ps"], "without -p");
    store.starts(&volume, 1);

    assert!(store.ok("a", &["compose", "ps"]).contains("job"));
    assert!(store.ok("a", &["compose", "logs"]).contains("ready"));
    let exec = ["compose", "exec", "-T", "job", "cat", "/data/starts"];
    assert_eq!(store.ok("a", &exec), "start\n");
    store.ok("a", &["compose", "down"]);
    store.refused("a", &["ps"], "project");

    // The data stays in use, but not under another name.
    store.ok("a", &["compose", "up", "-d"]);
    store.starts(&volume, 2);
    store.ok("a", &["compose", "-p", "other", "up", "-d"]);
    store.starts("other_data", 1);
    store.ok("a", &["compose", "-p", "other", "down"]);
    store.ok("a", &["compose", "down"]);
    store.starts(&volume, 2);
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn a_renamed_file_does_not_share_data_with_an_earlier_version() {
    let store = Store::new();
    let write = |name: &str, external: &str, bind: &str| {
        let yaml = YAML.replace("data:/data\"]", &format!("data:/data\", \"{bind}:/bind\"]"));
        let yaml = yaml.replace("{}", external);
        fs::write(store.0.join("a").join(name), yaml).unwrap();
    };
    for dir in ["one", "two"] {
        fs::create_dir(store.0.join(dir)).unwrap();
    }
    store.ok("a", &["volume", "create", "shared"]);
    let shared = "{external: true, name: shared}";
    let bind = |dir: &str| store.0.join(dir).to_str().unwrap().to_owned();
    write("compose.yaml", shared, &bind("one"));
    let old = old_key(&store.0.join("a/compose.yaml"));
    store.start_previous(&old);
    store.starts("shared", 1);

    // The new name has another hash, so only the shared data tells.
    fs::remove_file(store.0.join("a/compose.yaml")).unwrap();
    let name = old.strip_prefix("compose-").unwrap();
    let stop = format!("bolt compose -p {name} down");
    write("compose.yml", shared, &bind("two"));
    store.refused("a", &["up", "-d"], "volumes/shared");
    store.refused("a", &["up"], &stop);
    write("compose.yml", "{}", &bind("one"));
    store.refused("a", &["up", "-d"], &bind("one"));
    store.starts("shared", 1);

    // Nothing is shared now, so a warning is enough.
    write("compose.yml", "{}", &bind("two"));
    let out = store.compose("a", &["up", "-d"]);
    let warning = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success() && warning.contains(&stop), "{warning}");
    store.starts("a_data", 1);
    store.ok("a", &["compose", "down"]);
    assert!(store
        .ok("a", &["compose", "-p", name, "ps"])
        .contains("job"));
    store.ok("a", &["compose", "-p", name, "down"]);
    write("compose.yml", shared, &bind("one"));
    store.ok("a", &["compose", "up", "-d"]);
    store.starts("shared", 2);
    store.ok("a", &["compose", "down"]);
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn a_renamed_file_does_not_share_data_with_a_restarting_service() {
    let store = Store::new();
    store.ok("a", &["volume", "create", "shared"]);
    let yaml = YAML.replace("{}", "{external: true, name: shared}");
    let file = store.0.join("a/compose.yaml");
    fs::write(&file, yaml.replace("exec sleep 300", "exit 1")).unwrap();
    let old = old_key(&file);
    store.start_previous(&old);

    // Between two restarts nothing is mounted that could be compared.
    fs::rename(&file, store.0.join("a/compose.yml")).unwrap();
    let name = old.strip_prefix("compose-").unwrap();
    let stop = format!("bolt compose -p {name} down");
    for _ in 0..20 {
        store.refused("a", &["up", "-d"], &stop);
        std::thread::sleep(Duration::from_millis(50));
    }
    store.ok("a", &["compose", "-p", name, "down"]);
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn equal_names_in_two_directories_do_not_control_each_other() {
    let store = Store::new();
    for dir in ["a", "b"] {
        let file = store.0.join(dir).join("compose.yaml");
        fs::write(file, format!("name: same\n{YAML}")).unwrap();
    }
    store.ok("a", &["compose", "up", "-d"]);
    store.starts("same_data", 1);
    let owner = store.0.join("a/compose.yaml");
    let owner = owner.to_str().unwrap();
    for args in [&["ps"][..], &["logs"], &["down"], &["up"], &["up", "-d"]] {
        store.refused("b", args, owner);
    }
    store.refused("a", &["up", "-d"], "already running");

    // The same holds after the project's directory moved.
    fs::rename(store.0.join("a"), store.0.join("c")).unwrap();
    store.refused("c", &["down"], owner);
    store.refused("c", &["up", "-d"], owner);
    store.starts("same_data", 1);
    assert!(store
        .ok("c", &["compose", "-p", "same", "ps"])
        .contains("job"));
    store.ok("c", &["compose", "-p", "same", "down"]);
    store.ok("b", &["compose", "up", "-d"]);
    store.starts("same_data", 2);
    store.ok("b", &["compose", "down"]);
}

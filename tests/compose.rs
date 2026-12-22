mod common;

use std::{
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

struct Store(PathBuf);

impl Store {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = env::temp_dir().join(format!(
            "bolt-compose-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn bolt(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bolt"));
        cmd.current_dir(&self.0)
            .env("BOLT_HOME", self.0.join("store"));
        cmd
    }

    fn compose(&self, yaml: &str, args: &[&str], status: i32) -> Output {
        fs::write(self.0.join("compose.yaml"), yaml).unwrap();
        let out = self.bolt().arg("compose").args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(status), "{yaml}: {out:?}");
        out
    }

    /// Docker accepts the project, so `config` does too. It must say why
    /// `up` refuses to run it, and `up` must not touch the store.
    fn refuse(&self, yaml: &str) {
        let config = self.compose(yaml, &["config", "-q"], 0);
        let reason = String::from_utf8(config.stderr).unwrap();
        let reason = reason
            .split_once("cannot run this project: ")
            .unwrap_or_else(|| panic!("{yaml}: expected a warning, found {reason:?}"))
            .1;
        let up = self.compose(yaml, &["up"], 125);
        let error = String::from_utf8(up.stderr).unwrap();
        assert!(error.contains(reason.trim()), "{yaml}: {reason} / {error}");
        assert!(!self.0.join("store").exists(), "{yaml}");
    }

    /// Both commands can use the project, with no warning about `up`.
    fn accept(&self, yaml: &str) -> String {
        let config = self.compose(yaml, &["config"], 0);
        let warnings = String::from_utf8(config.stderr).unwrap();
        assert!(!warnings.contains("cannot run"), "{yaml}: {warnings}");
        String::from_utf8(config.stdout).unwrap()
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const EXAMPLE: &str = include_str!("../examples/compose.yaml");

#[test]
fn config_checks_dependencies_offline_and_roundtrips() {
    let store = Store::new();
    assert!(store
        .bolt()
        .args(["compose", "--help"])
        .output()
        .unwrap()
        .status
        .success());
    let output = store.compose(EXAMPLE, &["config"], 0);
    let normalized = String::from_utf8(output.stdout).unwrap();
    assert!(normalized.contains("$$RESULT"));
    assert_eq!(
        store
            .compose(&normalized, &["config", "--services"], 0)
            .stdout,
        b"prepare\ncheck\n"
    );
    let short="services:\n  a: {image: demo, command: [echo], depends_on: [z]}\n  z: {image: demo, command: [echo]}";
    assert_eq!(
        store.compose(short, &["config", "--services"], 0).stdout,
        b"z\na\n"
    );
    store.compose(
        "services: {job: {image: demo, command: [echo], cpus: 0.5, mem_limit: 64m, pids_limit: 8}}",
        &["config"],
        0,
    );
    assert!(!store.0.join("store").exists());
}

#[test]
fn config_selectors_validate_offline_without_printing_the_environment() {
    let store = Store::new();
    let yaml = r#"
services:
  api:
    image: server:local
    environment: {PASSWORD: inline-secret}
    depends_on: [prepare]
    volumes: ["data:/data"]
  prepare:
    image: seed:local
    build: .
  worker:
    image: server:local
    env_file: worker.env
volumes:
  data: {name: external-store}
  cache: {}
"#;
    fs::write(store.0.join("worker.env"), "TOKEN=file-secret\n").unwrap();
    for (flag, expected) in [
        ("--services", "prepare\napi\nworker\n"),
        ("--images", "seed:local\nserver:local\nserver:local\n"),
        ("--volumes", "cache\ndata\n"),
        ("--quiet", ""),
        ("-q", ""),
    ] {
        let result = store.compose(yaml, &["config", flag], 0);
        assert_eq!(result.stdout, expected.as_bytes(), "{flag}");
        assert!(result.stderr.is_empty());
        // An invalid file on the last service must prevent all output.
        fs::write(store.0.join("worker.env"), "TOKEN='file-secret\n").unwrap();
        let failed = store.compose(yaml, &["config", flag], 125);
        assert!(failed.stdout.is_empty());
        let error = String::from_utf8(failed.stderr).unwrap();
        assert!(error.contains("worker.env") && !error.contains("secret"));
        fs::write(store.0.join("worker.env"), "TOKEN=file-secret\n").unwrap();
    }
    assert!(store
        .compose(EXAMPLE, &["config", "--volumes"], 0)
        .stdout
        .is_empty());
    assert!(!store.0.join("store").exists());
}

#[test]
fn config_selectors_are_exclusive_and_scoped_to_config() {
    let store = Store::new();
    let flags = ["--services", "--images", "--volumes", "--quiet", "-q"];
    for flag in flags {
        for other in flags {
            let result = store.compose(EXAMPLE, &["config", flag, other], 125);
            assert!(result.stdout.is_empty());
        }
        let result = store.compose(EXAMPLE, &["up", flag], 125);
        assert!(result.stdout.is_empty());
    }
    assert!(!store.0.join("store").exists());
}

#[test]
fn config_distinguishes_inherited_and_cleared_image_defaults() {
    let store = Store::new();
    let yaml = r#"
services:
  a: {image: demo}
  b: {image: demo, entrypoint: null, command: null}
  c: {image: demo, command: []}
  d: {image: demo, entrypoint: [], command: [echo, '$$HOME']}
  e: {image: demo, entrypoint: [echo, '$$PATH']}
"#;
    let normalized = String::from_utf8(store.compose(yaml, &["config"], 0).stdout).unwrap();
    let project: yaml_serde::Value = yaml_serde::from_str(&normalized).unwrap();
    let services = &project["services"];
    // Like Docker Compose, treat null as an absent field.
    assert_eq!(services["a"], services["b"]);
    assert!(services["a"].get("command").is_none());
    assert!(services["a"].get("entrypoint").is_none());
    assert_eq!(services["c"]["command"].as_sequence().unwrap().len(), 0);
    assert_eq!(services["d"]["entrypoint"].as_sequence().unwrap().len(), 0);
    assert_eq!(services["d"]["command"][1], "$$HOME");
    assert_eq!(services["e"]["entrypoint"][1], "$$PATH");
    assert_eq!(
        store
            .compose(&normalized, &["config", "--services"], 0)
            .stdout,
        b"a\nb\nc\nd\ne\n"
    );
    assert!(!store.0.join("store").exists());
}

#[test]
fn external_volumes_validate_offline_and_fail_before_build_or_launch() {
    let store = Store::new();
    let yaml = r#"
volumes:
  files: {external: true, name: shared-files}
  other: {external: false}
services:
  first: {image: demo, build: ., command: [echo, started]}
  later:
    image: demo
    depends_on: [first]
    volumes: ["files:/data:ro", "other:/out"]
    command: [cat, /data/message]
"#;
    let normalized = String::from_utf8(store.compose(yaml, &["config"], 0).stdout).unwrap();
    assert!(normalized.contains("external: true"));
    assert_eq!(
        store
            .compose(&normalized, &["config", "--volumes"], 0)
            .stdout,
        b"files\nother\n"
    );
    for invalid in [
        "{external: [true]}",
        "{external: true, driver: local}",
        "{external: true, labels: {project: test}}",
        "[shared-files, true]",
    ] {
        let bad = yaml.replace("{external: true, name: shared-files}", invalid);
        store.compose(&bad, &["config", "--quiet"], 125);
    }
    for unusual in ["{external: 'true'}", "{external: {name: cache}}"] {
        store.accept(&yaml.replace("{external: true, name: shared-files}", unusual));
    }
    for refused in ["'../outside'", "''", "/outside"] {
        store.refuse(&yaml.replace("name: shared-files", &format!("name: {refused}")));
    }
    store.refuse(&yaml.replace("{external: false}", "{name: shared-files}"));
    assert!(!store.0.join("store").exists());
    for args in [&["up"][..], &["up", "--build"], &["up", "-d"]] {
        let result = store.compose(&normalized, args, 125);
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("external volume \"shared-files\""),
            "{result:?}"
        );
        assert!(result.stdout.is_empty());
        assert!(!store.0.join("store/volumes").exists());
    }

    let volumes = store.0.join("store/volumes");
    fs::create_dir_all(&volumes).unwrap();
    std::os::unix::fs::symlink(&store.0, volumes.join("shared-files")).unwrap();
    let result = store.compose(yaml, &["up"], 125);
    assert!(String::from_utf8_lossy(&result.stderr).contains("external volume"));
}

#[test]
fn up_builds_only_missing_images_also_with_full_names() {
    let store = Store::new();
    let yaml = |image: &str| {
        format!("services: {{app: {{image: '{image}', build: app, command: [/missing]}}}}")
    };
    let up = |image: &str| {
        fs::write(store.0.join("compose.yaml"), yaml(image)).unwrap();
        // Without buildctl on PATH an attempted build has its own error.
        let out = store
            .bolt()
            .env("PATH", "")
            .args(["compose", "up"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        String::from_utf8(out.stderr).unwrap()
    };
    let mut tar = tar::Builder::new(Vec::new());
    for name in ["bin", "dev", "proc", "tmp"] {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_mode(0o755);
        header.set_size(0);
        tar.append_data(&mut header, name, &[][..]).unwrap();
    }
    fs::write(store.0.join("root.tar"), tar.into_inner().unwrap()).unwrap();
    fs::create_dir(store.0.join("app")).unwrap();
    fs::write(store.0.join("app/Dockerfile"), "FROM scratch\n").unwrap();
    for image in ["registry.example:5000/team/app:v1", "demo:1"] {
        let error = up(image);
        assert!(error.contains("buildctl"), "{error}");
        let import = store.bolt().args(["import", image, "root.tar"]).output();
        assert!(import.unwrap().status.success());
        let error = up(image);
        assert!(!error.contains("buildctl"), "{error}");
    }
    assert!(!up("docker.io/library/demo:1").contains("buildctl"));
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn external_volumes_use_existing_data_and_keep_labels_across_projects() {
    let store = setup();
    let yaml = r#"
volumes:
  data: {external: true}
  alias: {name: data, external: true}
  unused: {external: true}
services:
  prepare:
    image: demo
    volumes: ["./seed:/seed"]
    command: [touch, /seed/started]
  read:
    image: demo
    depends_on: [prepare]
    volumes: ["data:/input:ro", "alias:/copy:ro"]
    command: [cat, /input/value, /copy/value]
"#;
    store.compose(yaml, &["pull"], 0);
    for args in [&["up"][..], &["up", "-d"]] {
        store.compose(yaml, args, 125);
        assert!(!store.0.join("seed/started").exists());
    }
    let create = store
        .bolt()
        .args(["volume", "create", "--label", "team=ci", "data"])
        .output()
        .unwrap();
    assert!(create.status.success(), "{create:?}");
    let volumes = store.0.join("store/volumes");
    fs::write(volumes.join("data/value"), b"stored\n").unwrap();
    assert_eq!(store.compose(yaml, &["up"], 0).stdout, b"stored\nstored\n");
    fs::write(store.0.join("second.yaml"), yaml).unwrap();
    let supervised = store.compose(
        yaml,
        &["-f", "second.yaml", "up", "--exit-code-from", "read"],
        0,
    );
    assert_eq!(supervised.stdout, b"stored\nstored\n");
    assert!(store.0.join("seed/started").exists());
    assert_eq!(fs::read_dir(&volumes).unwrap().count(), 1);
    assert_eq!(fs::read(volumes.join("data/value")).unwrap(), b"stored\n");
    let inspect = store
        .bolt()
        .args(["volume", "inspect", "data"])
        .output()
        .unwrap();
    assert!(inspect.status.success(), "{inspect:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&inspect.stdout).unwrap()[0]["Labels"]["team"],
        "ci"
    );
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn foreground_down_releases_external_volumes_before_acknowledging() {
    let store = setup();
    let yaml = r#"
volumes:
  input: {external: true}
services:
  reader:
    image: demo
    volumes: ["input:/data:ro", "./seed:/seed"]
    command: [sh, -ec, 'touch /seed/ready; exec sleep 10']
"#;
    fs::write(store.0.join("compose.yaml"), yaml).unwrap();
    let volume = |action| {
        store
            .bolt()
            .args(["volume", action, "input"])
            .output()
            .unwrap()
    };
    let create = volume("create");
    assert!(create.status.success(), "{create:?}");
    let mut up = store
        .bolt()
        .args(["compose", "up", "--exit-code-from", "reader"])
        .spawn()
        .unwrap();
    let ready = (0..100).any(|_| {
        if store.0.join("seed/ready").exists() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
        false
    });
    let busy = volume("rm");
    let down = store
        .bolt()
        .args(["compose", "down", "-t", "0"])
        .output()
        .unwrap();
    // Removal must succeed before waiting for the foreground CLI to exit.
    let removed = volume("rm");
    let status = up.wait().unwrap();
    assert!(ready, "reader never started");
    assert_eq!(busy.status.code(), Some(125), "{busy:?}");
    assert!(down.status.success(), "{down:?}");
    assert!(removed.status.success(), "{removed:?}");
    assert!(status.success(), "{status:?}");
}

#[test]
fn process_limits_and_shared_memory_are_checked_before_launch() {
    let store = Store::new();
    let job = |option| format!("services:\n  job: {{image: demo, command: [echo], {option}}}");
    let yaml = job("ulimits: {core: 0, nofile: {soft: 64, hard: 128}}, shm_size: 1.5m");
    let normalized = store.accept(&yaml);
    assert_eq!(store.accept(&normalized), normalized);
    let config: serde_json::Value = yaml_serde::from_str(&normalized).unwrap();
    let service = &config["services"]["job"];
    assert_eq!(service["shm_size"], "1572864");
    assert_eq!(service["ulimits"]["core"], 0);
    assert_eq!(service["ulimits"]["nofile"]["hard"], 128);
    store.accept(&job("shm_size: 0, ulimits: {nofile: 64}"));
    for bad in [
        "shm_size: 1",
        "ulimits: {unknown: 123}",
        "ulimits: {nofile: -2}",
        "ulimits: {nofile: {soft: 128, hard: 64}}",
        "ulimits: {nofile: {soft: -1, hard: 64}}",
        "build: {context: ., ulimits: {nofile: 64}}",
    ] {
        store.refuse(&job(bad));
    }
    store.compose(&job("ulimits: {nofile: {soft: 64}}"), &["config"], 125);
    assert!(!store.0.join("store").exists());
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn service_process_limits_and_shared_memory_apply_in_both_modes() {
    let store = setup();
    let yaml = r#"
services:
  check:
    image: demo
    read_only: true
    shm_size: 1m
    ulimits: {core: 0, nofile: {soft: 64, hard: 128}}
    command:
      - sh
      - -ec
      - |
        ulimit -Sc
        ulimit -Hc
        ulimit -Sn
        ulimit -Hn
        head -c 1m /dev/zero >/dev/shm/full
        if (echo overflow >/dev/shm/extra) 2>/dev/null; then exit 1; fi
        echo full
"#;
    for args in [&["up"][..], &["up", "--exit-code-from", "check"]] {
        let out = store.compose(yaml, args, 0);
        assert_eq!(out.stdout, b"0\n0\n64\n128\nfull\n", "{out:?}");
    }
}

#[test]
fn service_extra_hosts_are_validated_offline() {
    let store = Store::new();
    let job = |option| format!("services:\n  job: {{image: demo, command: [echo], {option}}}");
    for hosts in [
        "extra_hosts: {db: 192.0.2.12, replica: '[2001:db8::7]'}",
        "extra_hosts: ['db:192.0.2.12', 'replica=[2001:db8::7]']",
    ] {
        let config = store.accept(&job(hosts));
        let value: serde_json::Value = yaml_serde::from_str(&config).unwrap();
        assert_eq!(
            value["services"]["job"]["extra_hosts"],
            serde_json::json!(["db=192.0.2.12", "replica=2001:db8::7"])
        );
    }
    for invalid in [
        "extra_hosts: ['db=internal.test']",
        "extra_hosts: ['db=host-gateway']",
        "extra_hosts: ['db other=192.0.2.9']",
        r#"extra_hosts: ["db\nother=192.0.2.9"]"#,
        "extra_hosts: ['db=192.0.2.9'], volumes: ['./settings:/etc']",
    ] {
        store.refuse(&job(invalid));
    }
    store.refuse(
        "services:\n  server: {image: demo, network_mode: loopback}\n  client: {image: demo, network_mode: 'service:server', extra_hosts: ['db=192.0.2.9']}",
    );
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn service_extra_hosts_are_private_even_when_offline() {
    let store = setup();
    let yaml = r#"
services:
  first:
    image: demo
    network_mode: none
    read_only: true
    extra_hosts:
      private.test: [192.0.2.8, "2001:db8::9"]
    command: [cat, /etc/hosts]
  second:
    image: demo
    depends_on: [first]
    extra_hosts: ["other.test:192.0.2.10"]
    command: [cat, /etc/hosts]
"#;
    let out = store.compose(yaml, &["up"], 0);
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.matches("\tprivate.test\n").count(), 2, "{text}");
    assert!(text.contains("192.0.2.8\tprivate.test\n2001:db8::9\tprivate.test\n"));
    assert!(text.ends_with("192.0.2.10\tother.test\n"), "{text}");
}

#[test]
fn service_cpu_and_swap_controls_are_validated_before_launch() {
    let store = Store::new();
    let job = |options| format!("services:\n  job: {{image: demo, {options}}}");
    for options in [
        "cpu_quota: 25000, cpu_period: 50000, cpu_shares: 512, cpuset: '0-2,4'",
        "cpu_quota: -1, cpu_period: 100000",
        "cpus: 0.5, cpu_shares: 0, cpu_quota: 0, cpu_period: 0, cpuset: ''",
        "mem_limit: 64m, memswap_limit: 64m",
        "memswap_limit: 96m, deploy: {resources: {limits: {memory: 64m}}}",
        "mem_limit: 64m, memswap_limit: -1",
        "memswap_limit: 0",
    ] {
        let normalized = store.accept(&job(options));
        store.accept(&normalized);
    }
    for options in [
        "cpus: 0.5, cpu_quota: 50000",
        "deploy: {resources: {limits: {cpus: 1}}}, cpu_period: 50000",
        "cpu_period: -1",
        "cpu_period: 1000001",
        "cpu_quota: -2",
        "cpu_quota: 999",
        "cpu_shares: 1",
        "cpu_shares: 262145",
        "cpuset: '3-1'",
        "memswap_limit: 64m",
        "mem_limit: 64m, memswap_limit: 63m",
        "mem_limit: 64m, memswap_limit: '9223372036854775808'",
    ] {
        store.refuse(&job(options));
    }
}

#[test]
fn service_memory_reservations_are_checked_against_limits() {
    let store = Store::new();
    let job = |option| format!("services:\n  job: {{image: demo, mem_limit: 64m, {option}}}");
    for option in [
        "mem_reservation: 32m",
        "deploy: {resources: {reservations: {memory: 32m}}}",
        "mem_reservation: 32768k, deploy: {resources: {reservations: {memory: 32m}}}",
    ] {
        let out = store.compose(&job(option), &["config", "-q"], 0);
        assert!(out.stderr.is_empty(), "{out:?}");
    }
    store.refuse(&job("mem_reservation: 65m"));
    store.refuse(&job("deploy: {resources: {reservations: {memory: 65m}}}"));
    store.compose(
        &job("mem_reservation: 32m, deploy: {resources: {reservations: {memory: 16m}}}"),
        &["config"],
        125,
    );
}

#[test]
fn reject_invalid_or_unsupported_jobs_before_launch() {
    let store = Store::new();
    let job = |option| format!("services:\n  job: {{image: demo, command: [echo], {option}}}");
    for invalid in [
        "volumes: ['missing:/data']",
        "network_mode: service:missing",
        "privileged: maybe",
        "volumes: [{type: tmpfs, target: /data, tmpfs: {mode: rwx}}]",
        "volumes: [{type: tmpfs, target: /data, tmpfs: {mode: 0o17777}}]",
        "ports: ['80:80/foo']",
        "ports: ['1-2:1-3']",
        "ports: [{published: 80}]",
        "mem_limit: lots",
        "stop_grace_period: 10",
        "environment: {A: [1]}",
        "environment: {A: '${SECRET'}",
        "environment: {A: '${SECRET:?required}'}",
        "depends_on: [missing]",
        "depends_on: [job]",
        "depends_on: {job: {condition: service_healthy}}",
        "read_only: true, read_only: false",
        "networks: [missing]",
        "secrets: [missing]",
        "memory: 5m",
        "user: 1000",
        "scale: 2, deploy: {replicas: 3}",
        "scale: 2, container_name: one",
        "healthcheck: {test: [curl, x]}",
    ] {
        let out = store.compose(&job(invalid), &["config"], 125);
        assert!(out.stdout.is_empty());
    }
    for refused in [
        "volumes: [{type: bind, source: ., target: /data, volume: {subpath: a}}]",
        "volumes: [{type: volume, target: /data, bind: {propagation: rslave}}]",
        "volumes: ['.:/data:rshared']",
        "volumes: ['T:/dir:/data:ro']",
        "volumes: [{type: tmpfs, source: a, target: /data}]",
        "volumes: [{type: bind, source: ., target: /data, tmpfs: {size: 1m}}]",
        "ports: ['127.0.0.1:9000:80/sctp']",
        "ports: ['9000:80'], network_mode: none",
        "build: {context: ., network: host}",
        "build: {context: ., privileged: true}",
        "build: {context: ., shm_size: 1m}",
        "build: {context: ., no_cache: true, no_cache_filter: [deps]}",
        "build: {context: ., no_cache_filter: ['deps,,package']}",
        "build: {context: ., platforms: [linux/amd64, linux/arm64]}",
        "build: {context: ., cache_to: ['type=registry,ref=x']}",
        "build: {context: ., additional_contexts: {a: 'service:job'}}",
        "build: {context: ., additional_contexts: {a: 'service:none'}}",
        "network_mode: host",
        "cap_add: [NET]",
        "cap_drop: [CAP_UNKNOWN]",
        "security_opt: [label=type:custom]",
        "working_dir: relative",
        "mem_limit: 10",
        "stop_grace_period: 601s",
        "restart: sometimes",
        "gpus: all",
        "devices: [/dev/fuse]",
        "pid: host",
        "tty: true",
        "sysctls: {net.core.somaxconn: 1024}",
        "scale: 2",
        "deploy: {resources: {reservations: {devices: [{capabilities: [gpu]}]}}}",
    ] {
        store.refuse(&job(refused));
    }
    for accepted in [
        "stop_grace_period: 0s",
        "stop_grace_period: 250ms",
        "stop_grace_period: 10m",
        "build: https://example.com/context.git#v1:app",
        "build: {context: ., no_cache_filter: package}",
        "build: {context: ., no_cache_filter: [test, package]}",
        "build: {context: ., ssh: [default], labels: {a: b}, tags: [x:1], provenance: false}",
        "build: {dockerfile_inline: FROM demo, extra_hosts: ['db:10.0.0.1'], network: none}",
        "build: {context: ., platforms: [linux/arm64], cache_from: [x, 'type=local,src=c']}",
        "build: {context: ., additional_contexts: {docs: ../docs, b: 'docker-image://busybox'}}",
    ] {
        store.accept(&job(accepted));
    }
    // Paths are cleaned by name, as Docker Compose does.
    store.compose(&job("volumes: ['./a/../b:/data']"), &["config"], 0);
    for invalid in [
        "services: {job: {image: demo, command: [echo, 7]}}",
        r#"services: {job: {image: demo, command: [echo, "a\0b"]}}"#,
        "services: {job: {image: demo, entrypoint: [echo, false]}}",
        r#"services: {job: {image: demo, entrypoint: [echo, "a\0b"]}}"#,
        "services: {job: {image: demo, command: [echo]}, job: {image: demo, command: [echo]}}",
        "services: {a: {image: demo, command: [echo], depends_on: [b]}, b: {image: demo, command: [echo], depends_on: [a]}}",
        "services: {job: {command: [echo]}}",
        "services: {job: null}",
        "services: [job]",
        "services: {'a b': {image: demo}}",
        "services: {job: {image: demo}}\nother: 1",
        "version: '3'",
        "",
    ] {
        store.compose(invalid, &["config"], 125);
    }
    for refused in [
        "services: {}",
        "services: {job: {image: demo, command: ['']}}",
        "services: {job: {image: demo, entrypoint: ['']}}",
        "services: {job: {image: demo, entrypoint: []}}",
        "services: {job: {image: demo, entrypoint: [], command: []}}",
        "services: {job: {image: '-e', command: [echo]}}",
        "services:\n  init: {image: demo, restart: always}\n  app: {image: demo, depends_on: {init: {condition: service_completed_successfully}}}",
        "services:\n  db: {image: demo, healthcheck: {disable: true}}\n  app: {image: demo, depends_on: {db: {condition: service_healthy}}}",
    ] {
        store.refuse(refused);
    }
    store.compose(EXAMPLE, &["up", "-d"], 125);
    let large = format!("{EXAMPLE}\n#{}", "x".repeat(1_048_576));
    let out = store.compose(&large, &["config"], 125);
    assert!(String::from_utf8_lossy(&out.stderr).contains("exceeds 1 MiB"));
}

#[test]
#[ignore = "BOLT_TEST_ROOTFS=/absolute/path/alpine.tgz cargo test --test compose -- --ignored"]
fn actual_isolated_jobs_and_error_propagation() {
    let store = Store::new();
    let archive = env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
    let import = store
        .bolt()
        .args(["import", "alpine:demo"])
        .arg(archive)
        .output()
        .unwrap();
    assert!(import.status.success(), "{import:?}");
    let pull = store.compose(EXAMPLE, &["pull"], 0);
    assert_eq!(pull.stdout, b"alpine:demo ready\n");
    let out = store.compose(EXAMPLE, &["-f", "compose.yaml", "up"], 0);
    assert_eq!(out.stdout, b"prepared\nverified\n");

    fs::write(
        store.0.join("base.env"),
        "APP=old\nMODE=dev\nRESET=nonempty\n",
    )
    .unwrap();
    fs::write(store.0.join("new.env"), "APP=mid\nMODE=prod\n").unwrap();
    fs::write(store.0.join("raw.env"), "RAW=\"$HOME\"\n").unwrap();
    let from_files = r#"
services:
  check:
    image: alpine:demo
    env_file:
      - ./base.env
      - {path: .local.env, required: false}
      - new.env
      - {path: raw.env, format: raw}
    environment: {APP: explicit, RESET: ''}
    command: [/bin/sh, -ec, 'echo "$$APP|$$MODE|$$RESET|$$RAW"']
"#;
    assert_eq!(
        store.compose(from_files, &["up"], 0).stdout,
        b"explicit|prod||\"$HOME\"\n"
    );

    let fail = EXAMPLE.replace("cat marker", "exit 41");
    assert!(store.compose(&fail, &["up"], 41).stdout.is_empty());
    let missing = EXAMPLE.replacen("alpine:demo", "missing:demo", 1);
    assert!(store.compose(&missing, &["up"], 125).stdout.is_empty());
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn image_defaults_and_service_overrides_in_batch_and_supervised_jobs() {
    let store = Store::new();
    common::archive(
        &store.0.join("image.tar"),
        serde_json::json!({
            "Entrypoint": ["/bin/sh", "-ec", "echo \"$GREETING:$PWD:$#:$*\"", "image"],
            "Cmd": ["default", "args"],
            "Env": ["GREETING=image"],
            "WorkingDir": "/tmp"
        }),
    );
    let pull = store
        .bolt()
        .args(["pull", "docker-archive:image.tar", "demo"])
        .output()
        .unwrap();
    assert!(pull.status.success(), "{pull:?}");
    let yaml = r#"
services:
  a: {image: demo}
  b: {image: demo, entrypoint: null, command: null}
  c:
    image: demo
    working_dir: /
    environment: {GREETING: override}
    command: ["two words", "$$literal"]
  d: {image: demo, command: []}
  e: {image: demo, entrypoint: [/bin/echo, '$$entry']}
  f: {image: demo, entrypoint: [], command: [/bin/echo, replacement]}
  g: {image: demo, entrypoint: [/bin/echo, custom], command: [arguments]}
"#;
    let out = store.compose(yaml, &["up"], 0);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "image:/tmp:2:default args\nimage:/tmp:2:default args\noverride:/:2:two words $literal\nimage:/tmp:0:\n$entry\nreplacement\ncustom arguments\n"
    );
    let supervised = store.compose(
        "services: {web: {image: demo}}",
        &["up", "--exit-code-from", "web"],
        0,
    );
    assert_eq!(supervised.stdout, b"image:/tmp:2:default args\n");
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn missing_image_command_fails_before_any_service_starts() {
    let store = setup();
    let yaml = r#"
services:
  first:
    image: demo
    volumes: ["./seed:/seed"]
    command: [touch, /seed/started]
  last:
    image: demo
    depends_on:
      first: {condition: service_completed_successfully}
"#;
    store.compose(yaml, &["config"], 0);
    store.compose(yaml, &["pull"], 0);
    for args in [
        &["up"][..],
        &["up", "-d"],
        &["up", "--exit-code-from", "last"],
    ] {
        let failure = store.compose(yaml, args, 125);
        assert!(
            String::from_utf8_lossy(&failure.stderr).contains("service last"),
            "{failure:?}"
        );
        assert!(!store.0.join("seed/started").exists());
    }
}

const STACK: &str = r#"
volumes:
  files: {}
services:
  init:
    image: demo
    volumes: ["files:/site","./seed:/seed:ro"]
    command: [sh, -ec, "test -f /site/count || cp /seed/count /site/count"]
  web:
    image: demo
    volumes: ["files:/site"]
    ports: ["127.0.0.1:HOST_PORT:8080"]
    depends_on:
      init:
        condition: service_completed_successfully
    command:
      - sh
      - -ec
      - |
        n=$$(cat /site/count)
        echo $$((n+1)) > /site/count
        echo "web started"
        while true; do
          { printf 'HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\n'; cat /site/count; } | nc -l -p 8080 > /dev/null
        done
  worker:
    image: demo
    network_mode: service:web
    depends_on:
      web:
        condition: service_started
    command:
      - sh
      - -ec
      - |
        for i in 1 2 3 4 5 6 7 8 9 10; do
          if wget -T 1 -qO - http://127.0.0.1:8080 2>/dev/null; then exit 0; fi
          sleep .1
        done
        exit 7
"#;

#[test]
fn service_validation_is_offline() {
    let store = Store::new();
    let yaml = STACK.replace("HOST_PORT", "31002");
    let config = store.compose(&yaml, &["config"], 0);
    let roundtrip = String::from_utf8(config.stdout).unwrap();
    assert_eq!(
        store
            .compose(&roundtrip, &["config", "--services"], 0)
            .stdout,
        b"init\nweb\nworker\n"
    );
    store.refuse(&yaml.replace("network_mode: service:web", "ports: ['31002:8090']"));
    store.compose(
        &yaml.replace("network_mode: service:web", "network_mode: service:worker"),
        &["config"],
        125,
    );
    store.compose(&yaml, &["up", "-d", "--exit-code-from", "worker"], 125);
    store.compose(&yaml, &["up", "--exit-code-from", "missing"], 125);
    assert!(!store.0.join("store").exists());
}

fn setup() -> Store {
    let store = Store::new();
    let out = store
        .bolt()
        .args(["import", "demo"])
        .arg(env::var_os("BOLT_TEST_ROOTFS").unwrap())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    fs::create_dir(store.0.join("seed")).unwrap();
    fs::write(store.0.join("seed/count"), "40\n").unwrap();
    store
}

fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn fetch(port: u16) -> Option<String> {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(1)))
        .ok()?;
    stream.write_all(b"GET / HTTP/1.0\r\n\r\n").ok()?;
    let mut response = String::new();
    stream.read_to_string(&mut response).ok()?;
    response
        .strip_prefix("HTTP/1.0 200 OK\r\n")?
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.trim().to_owned())
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn detached_web_worker_volume_and_cleanup() {
    let store = setup();
    let port = free_port();
    let yaml = STACK.replace("HOST_PORT", &port.to_string());
    for expected in ["41", "42"] {
        store.compose(&yaml, &["up", "-d"], 0);
        struct Stop<'a>(&'a Store);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                let _ = self.0.bolt().args(["compose", "down"]).output();
            }
        }
        let cleanup = Stop(&store);
        store.compose(&yaml, &["up", "-d"], 125);
        let mut ok = false;
        for _ in 0..60 {
            let state = store.compose(&yaml, &["ps"], 0);
            let state = String::from_utf8_lossy(&state.stdout);
            if state.contains("worker\t-\texited (0)") && fetch(port).as_deref() == Some(expected) {
                ok = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            ok,
            "worker did not reach private web service or host did not receive HTTP response"
        );
        let logs = store.compose(&yaml, &["logs", "web"], 0);
        assert!(String::from_utf8_lossy(&logs.stdout).contains("web started"));
        assert_eq!(
            String::from_utf8_lossy(&store.compose(&yaml, &["logs", "worker"], 0).stdout).trim(),
            expected
        );
        store.compose(&yaml, &["logs", "missing"], 125);
        store.compose(&yaml, &["down"], 0);
        drop(cleanup);
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
        assert_eq!(
            fs::read_to_string(store.0.join("seed/count")).unwrap(),
            "40\n"
        );
    }
    let out = store.compose(&yaml, &["up", "--exit-code-from", "worker"], 0);
    assert_eq!(out.stdout, b"web started\n43\n");
}

#[test]
fn named_services_must_exist_and_bring_their_dependencies() {
    let store = Store::new();
    let yaml = "services:\n  a: {image: demo, depends_on: [b]}\n  b: {image: demo, profiles: [x]}\n  c: {image: demo, tty: true}\n";
    for (args, reason) in [
        (&["up", "missing"][..], "no such service: missing"),
        (&["pull", "c", "missing"], "no such service: missing"),
        (&["up", "a"], "a depends on b"),
        (&["up", "--no-deps", "a"], "a depends on b"),
        (
            &["up", "b", "--exit-code-from", "c"],
            "unknown exit service c",
        ),
        // Only a selected service can stop the command.
        (&["--profile", "x", "up", "c"], "tty"),
        (
            &["--profile", "x", "up", "a"],
            "resolving demo for service b",
        ),
        (
            &["--profile", "x", "up", "--no-deps", "a"],
            "resolving demo for service a",
        ),
        (&["build", "--x"], "usage"),
    ] {
        let out = store.compose(yaml, args, 125);
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(
            reason == "usage" || error.contains(reason),
            "{args:?}: {error}"
        );
    }
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn up_starts_the_named_services_and_their_dependencies() {
    let store = setup();
    let service = |rest: &str| format!("{{image: demo, command: [sleep, '300']{rest}}}");
    let yaml = format!(
        "services:\n  web: {}\n  db: {}\n  other: {}\n  tool: {}\n",
        service(", restart: always, depends_on: [db]"),
        service(", restart: always"),
        service(", restart: always"),
        service(", restart: always, profiles: [tools]"),
    );
    for (args, expected) in [
        (&["up", "-d", "web"][..], &["db", "web"][..]),
        (&["up", "-d", "--no-deps", "web"], &["web"]),
        (&["up", "-d", "tool", "other"], &["other", "tool"]),
        (&["up", "-d"], &["db", "other", "web"]),
    ] {
        store.compose(&yaml, args, 0);
        let state = store.compose(&yaml, &["ps"], 0);
        store.compose(&yaml, &["down"], 0);
        let state = String::from_utf8(state.stdout).unwrap();
        let all = ["db", "other", "tool", "web"];
        let found: Vec<&str> = all
            .into_iter()
            .filter(|name| {
                state
                    .lines()
                    .any(|line| line.starts_with(&format!("{name}\t")))
            })
            .collect();
        assert_eq!(found, expected, "{args:?}: {state}");
    }
}

#[test]
#[ignore = "requires rootless Linux namespaces"]
fn failed_services_stop_siblings_and_release_ports() {
    let store = setup();
    let port = free_port();
    let yaml = STACK.replace("HOST_PORT", &port.to_string()).replace(
        "test -f /site/count || cp /seed/count /site/count",
        "exit 42",
    );
    store.compose(&yaml, &["up"], 42);
    store.compose(&yaml, &["up", "-d"], 125);
    assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_ok());
}

#[test]
#[ignore = "requires native Linux namespace support"]
fn detached_start_requires_every_exec_and_a_live_starter() {
    let store = setup();
    let bad = r#"
services:
  active: {image: demo, command: [sh, -ec, 'echo started; sleep 30']}
  missing: {image: demo, command: [/missing-binary]}
"#;
    let failure = store.compose(bad, &["up", "-d"], 125);
    assert!(
        String::from_utf8_lossy(&failure.stderr).contains("missing"),
        "{failure:?}"
    );
    store.compose(bad, &["ps"], 125);
    let stalled = r#"
services:
  init: {image: demo, command: [sleep, "60"]}
  worker:
    image: demo
    depends_on:
      init: {condition: service_completed_successfully}
    command: [/bin/true]
"#;
    fs::write(store.0.join("compose.yaml"), stalled).unwrap();
    let mut starter = store.bolt().args(["compose", "up", "-d"]).spawn().unwrap();
    let active = || {
        store
            .bolt()
            .args(["compose", "ps"])
            .output()
            .unwrap()
            .status
            .success()
    };
    let wait = |want: bool| {
        (0..50).any(|_| {
            if active() == want {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
            false
        })
    };
    let had_init = wait(true);
    starter.kill().unwrap();
    starter.wait().unwrap();
    assert!(had_init);
    assert!(
        wait(false),
        "a stalled service survived starter cancellation"
    );
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn named_job_lifecycle_and_conflicts() {
    let store = setup();
    let start = || {
        store
            .bolt()
            .args([
                "run",
                "--name",
                "clock",
                "-d",
                "demo",
                "sh",
                "-ec",
                "echo running; sleep 30",
            ])
            .output()
            .unwrap()
    };
    let started = start();
    assert!(started.status.success(), "{started:?}");
    assert_eq!(started.stdout, b"clock\n");
    assert_eq!(start().status.code(), Some(125));
    let ps = store.bolt().arg("ps").output().unwrap();
    assert!(ps.status.success(), "{ps:?}");
    assert!(String::from_utf8_lossy(&ps.stdout).contains("clock\t"));
    let logs = || store.bolt().args(["logs", "clock"]).output().unwrap();
    assert!((0..40).any(|_| {
        if logs().stdout == b"running\n" {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
        false
    }));
    assert!(store
        .bolt()
        .args(["stop", "clock"])
        .status()
        .unwrap()
        .success());
    assert!(!logs().status.success());
    let ps = store.bolt().arg("ps").output().unwrap();
    assert!(ps.status.success() && !String::from_utf8_lossy(&ps.stdout).contains("clock"));
    for cmd in [["stop", "../x"], ["logs", "."], ["logs", "/root"]] {
        assert_eq!(
            store.bolt().args(cmd).output().unwrap().status.code(),
            Some(125)
        );
    }
}

#[test]
fn project_network_policy_is_validated_before_resolving_images() {
    let store = Store::new();
    let yaml = r#"
services:
  app:
    image: demo
    network_mode: bridge
    ports: ["32001:80"]
  db:
    image: demo
    network_mode: bridge
    ports: ["32002:80"]
  import:
    image: demo
    network_mode: none
"#;
    for mode in ["bridge", "slirp"] {
        let valid = yaml.replace("bridge", mode);
        let config = store.compose(&valid, &["config"], 0).stdout;
        store.compose(&String::from_utf8(config).unwrap(), &["config"], 0);
        let dynamic = valid
            .replace("\"32001:80\"", "80")
            .replace("32002:80", "127.0.0.1::80/tcp");
        let config = store.compose(&dynamic, &["config"], 0).stdout;
        store.compose(&String::from_utf8(config).unwrap(), &["config"], 0);
    }
    for invalid in [
        yaml.replace("\"32001:80\"", "0"),
        yaml.replace("\"32001:80\"", "65536"),
        yaml.replace("\"32001:80\"", "-1"),
        yaml.replace("\"32001:80\"", "true"),
    ] {
        store.compose(&invalid, &["config"], 125);
    }
    for refused in [
        yaml.replace("\"32001:80\"", "80, '0:80'"),
        yaml.replace("32002", "32001"),
        yaml.replace("  db:", "  APP:"),
        yaml.replace("  db:", "  api.LocalHost:"),
        yaml.replace("  db:", "  localhost:"),
        yaml.replace("  db:", "  db..local:"),
        yaml.replace("  db:", "  127.0.0.1:"),
        yaml.replace("  db:", "  db_bad:"),
        yaml.replacen("bridge", "loopback", 1),
        yaml.replacen("bridge", "slirp", 1),
        yaml.replacen("network_mode: bridge", "", 1),
        yaml.replace("network_mode: none", "network_mode: service:app"),
    ] {
        store.refuse(&refused);
    }
    assert!(!store.0.join("store").exists());
}

#[test]
fn service_domainname_is_validated_before_launch() {
    let store = Store::new();
    let job = |domain: &str| {
        format!("services:\n  app: {{image: demo, hostname: web, domainname: {domain}}}")
    };
    for domain in ["example.test", &"a".repeat(64)] {
        let config = store.accept(&job(domain));
        let value: serde_json::Value = yaml_serde::from_str(&config).unwrap();
        assert_eq!(value["services"]["app"]["domainname"], domain);
        store.accept(&config);
    }
    for invalid in [
        "'bad name'",
        "'#comment'",
        r#""a\nb""#,
        "é.test",
        &"a".repeat(65),
    ] {
        store.refuse(&job(invalid));
    }
    store.compose(&job("[example.test]"), &["config"], 125);
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn service_domainname_sets_the_kernel_domain_and_local_hosts_entry() {
    let store = setup();
    let offline = r#"
services:
  worker:
    image: demo
    network_mode: none
    hostname: worker
    domainname: batch.test
    command: [cat, /proc/sys/kernel/hostname, /proc/sys/kernel/domainname]
"#;
    let batch = store.compose(offline, &["up"], 0);
    assert_eq!(batch.stdout, b"worker\nbatch.test\n");
    let connected = r#"
services:
  web:
    image: demo
    network_mode: loopback
    hostname: web
    domainname: example.test
    read_only: true
    extra_hosts: ["cache.test=192.0.2.10"]
    command: [cat, /proc/sys/kernel/hostname, /proc/sys/kernel/domainname, /etc/hosts]
"#;
    let out = store.compose(connected, &["up", "--exit-code-from", "web"], 0);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("web\nexample.test\n"), "{text}");
    assert!(
        text.ends_with("127.0.0.1\tweb.example.test web\n192.0.2.10\tcache.test\n"),
        "{text}"
    );
}

#[test]
fn custom_dns_requires_routable_servers_and_explicit_outbound_access() {
    let store = Store::new();
    let app = |options: &str| format!("services:\n  app: {{image: demo, {options}}}");
    let project = |dns: &str| {
        format!(
            "networks: {{default: {{internal: false}}}}\n{}",
            app(&format!("dns: {dns}"))
        )
    };
    for yaml in [
        app("network_mode: slirp, dns: 192.0.2.53, dns_search: x.test, dns_opt: [rotate]"),
        project("[192.0.2.53, 192.0.2.54, 192.0.2.55]"),
        app("network_mode: none, dns: []"),
    ] {
        let config = store.accept(&yaml);
        store.accept(&config);
    }
    for dns in [
        "['']",
        "dns.test",
        "'192.0.2.1:53'",
        "0.0.0.0",
        "127.0.0.1",
        "'::ffff:127.0.0.1'",
        "'::ffff:169.254.1.1'",
        "169.254.1.1",
        "224.0.0.251",
        "255.255.255.255",
        "10.0.2.1",
        "10.0.2.34",
        "'2001:db8::1'",
        "[192.0.2.1, 192.0.2.2, 192.0.2.3, 192.0.2.4]",
    ] {
        store.refuse(&project(dns));
    }
    for options in [
        "dns: 192.0.2.53",
        "network_mode: loopback, dns: 192.0.2.53",
        "network_mode: none, dns: 192.0.2.53",
        "network_mode: slirp, dns: 192.0.2.53, volumes: ['./file:/etc/resolv.conf']",
        "network_mode: slirp, dns: 192.0.2.53, volumes: ['./config:/etc']",
    ] {
        store.refuse(&app(options));
    }
    store.refuse(&project("192.0.2.53").replace("internal: false", "internal: true"));
    store.refuse(&project("192.0.2.53").replace("internal: false", "external: true"));
    store.refuse("services:\n  web: {image: demo, network_mode: loopback}\n  app: {image: demo, network_mode: 'service:web', dns: 192.0.2.53}");
    store.compose(&project("[false]"), &["config"], 125);
}

#[test]
fn compose_merge_preserves_the_custom_dns_order_and_enforces_the_total() {
    let store = Store::new();
    fs::write(
        store.0.join("base.yaml"),
        "services: {app: {image: demo, network_mode: slirp, dns: 192.0.2.53}}",
    )
    .unwrap();
    let args = [
        "-f",
        "base.yaml",
        "-f",
        "compose.yaml",
        "config",
        "--format=json",
    ];
    let result = store.compose("services: {app: {dns: [192.0.2.55, 192.0.2.54]}}", &args, 0);
    let config: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        config["services"]["app"]["dns"],
        serde_json::json!(["192.0.2.53", "192.0.2.55", "192.0.2.54"])
    );
    let result = store.compose(
        "services: {app: {dns: [192.0.2.55, 192.0.2.54, 192.0.2.56]}}",
        &args,
        0,
    );
    assert!(String::from_utf8_lossy(&result.stderr).contains("at most 3 DNS servers"));
}

#[test]
fn service_resolver_options_need_a_visible_bridged_resolver() {
    let store = Store::new();
    let project = |settings: &str| format!("services:\n  app: {{image: demo, {settings}}}");
    for settings in [
        "network_mode: bridge, dns_search: app.test",
        "network_mode: slirp, dns_search: '.', dns_opt: ['timeout:1']",
        "network_mode: bridge, dns_search: [a.test, b.test], dns_opt: ['ndots:2', rotate]",
    ] {
        let config = store.accept(&project(settings));
        store.accept(&config);
    }
    for settings in [
        "dns_search: app.test",
        "network_mode: none, dns_opt: [rotate]",
        "network_mode: loopback, dns_search: app.test",
        "network_mode: bridge, dns: 192.0.2.10",
        "network_mode: bridge, dns_opt: ['two words']",
        "network_mode: bridge, dns_search: ['#comment']",
        r#"network_mode: bridge, dns_search: ["test\nnameserver 192.0.2.1"]"#,
        "network_mode: bridge, dns_opt: [rotate], volumes: ['./conf:/etc/resolv.conf']",
        "network_mode: bridge, dns_search: app.test, volumes: ['./config:/etc']",
    ] {
        store.refuse(&project(settings));
    }
    let many = (0..33).map(|i| format!("d{i}.test")).collect::<Vec<_>>();
    store.refuse(&project(&format!(
        "network_mode: bridge, dns_search: [{}]",
        many.join(", ")
    )));
    store.refuse(&project(&format!(
        "network_mode: bridge, dns_opt: [{}]",
        "x".repeat(1024)
    )));
}

#[test]
#[ignore = "requires a native Alpine rootfs and a private Linux bridge"]
fn resolver_files_are_private_to_each_compose_service() {
    let store = setup();
    let yaml = r#"
networks:
  default: {internal: true}
services:
  first:
    image: demo
    read_only: true
    dns_search: [one.test, two.test]
    dns_opt: ["timeout:1"]
    extra_hosts: ["cache.test=192.0.2.10"]
    command: [sh, -ec, 'grep -q cache.test /etc/hosts; cat /etc/resolv.conf']
  second:
    image: demo
    depends_on: {first: {condition: service_completed_successfully}}
    dns_search: "."
    dns_opt: ["ndots:2"]
    command: [cat, /etc/resolv.conf]
"#;
    let output = store.compose(yaml, &["up"], 0);
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "nameserver 10.0.2.1\nsearch one.test two.test\noptions timeout:1 ndots:0\n\
         nameserver 10.0.2.1\noptions ndots:2\n"
    );
}

#[test]
fn bridge_aliases_roundtrip_and_require_unambiguous_dns_names() {
    let store = Store::new();
    let yaml = r#"
networks:
  default: {internal: true}
services:
  web:
    image: demo
    networks:
      default:
        aliases: [api, Site.test]
  db:
    image: demo
  worker:
    image: demo
    networks: {default: null}
"#;
    for project in [
        yaml.to_owned(),
        yaml.replace("internal: true", "internal: false"),
        yaml.replace("default: null", "default: {}"),
        yaml.replace("default:", "private:"),
    ] {
        let normalized = String::from_utf8(store.compose(&project, &["config"], 0).stdout).unwrap();
        assert!(normalized.contains("Site.test"));
        assert_eq!(
            store.compose(&normalized, &["config"], 0).stdout,
            normalized.as_bytes()
        );
    }
    let prefix = format!("{}.", "x".repeat(63)).repeat(3);
    let longest = format!("{prefix}{}", "y".repeat(61));
    store.compose(&yaml.replace("Site.test", &longest), &["config"], 0);
    for invalid in [
        yaml.replace("default: null", "missing: {}"),
        yaml.replace("default: null", "default: {}, other: {}"),
        yaml.replace("default: null", "default: {aliases: api}"),
        yaml.replace("default: null", "default: []"),
        yaml.replace("default: null", "default: [[oops]]"),
        yaml.replace("default: null", "default: {aliases: [7]}"),
        yaml.replace("    networks:", "    network_mode: none\n    networks:"),
    ] {
        store.compose(&invalid, &["config"], 125);
    }
    for refused in [
        yaml.replace("api, Site.test", "api, API"),
        yaml.replace("api, Site.test", "WEB"),
        yaml.replace("api, Site.test", "db"),
        yaml.replace("default: null", "default: {aliases: [SITE.test]}"),
        yaml.replace("default: null", "default: {ipv4_address: 10.0.2.99}"),
        yaml.replace("default: null", "default: {aliases: [bad_name]}"),
        yaml.replace("default: null", "default: {aliases: [127.0.0.1]}"),
        yaml.replace("default: null", "default: {aliases: ['']}"),
        yaml.replace("Site.test", "x.LocalHost"),
        yaml.replace("Site.test", "localhost"),
        yaml.replace("Site.test", "bad..name"),
        yaml.replace("Site.test", &"a".repeat(64)),
        yaml.replace("Site.test", &format!("{longest}z")),
    ] {
        store.refuse(&refused);
    }
    assert!(!store.0.join("store").exists());
}

#[test]
fn named_bridge_requires_explicit_policy_and_valid_membership() {
    let store = Store::new();
    let project = include_str!("../examples/bridge.yaml");
    let yaml = store.compose(project, &["config"], 0);
    store.compose(std::str::from_utf8(&yaml.stdout).unwrap(), &["config"], 0);
    store.compose(
        &project.replace("internal: true", "internal: false"),
        &["config"],
        0,
    );
    let default = project
        .replace("backend:", "default:")
        .replace("    networks: [backend]\n", "");
    store.compose(&default, &["config"], 0);
    for unusual in [
        project.replace("internal: true", "internal: 'true'"),
        // Docker drops a network that no service joins.
        project.replace("backend:", "other: {internal: true}\n  backend:"),
    ] {
        store.accept(&unusual);
    }
    for invalid in [
        project.replace("backend:", "other:"),
        project.replace("[backend]", "[backend, backend]"),
        project.replace("[backend]", "[backend]\n    network_mode: none"),
    ] {
        store.compose(&invalid, &["config"], 125);
    }
    for refused in [
        default.replacen("    image:", "    network_mode: loopback\n    image:", 1),
        project.replace("internal: true", "external: true"),
        project.replace("internal: true", ""),
        project.replace("driver: bridge", "driver: host"),
        project.replace("[backend]", "[]"),
        project.replacen("networks: [backend]", "network_mode: bridge", 1),
    ] {
        store.refuse(&refused);
    }
    assert!(!store.0.join("store").exists());
}

#[test]
fn env_file_paths_follow_the_compose_file_and_config_keeps_values_private() {
    let store = Store::new();
    let subdir = store.0.join("nested");
    fs::create_dir(&subdir).unwrap();
    fs::write(
        subdir.join("settings.env"),
        "# settings\r\n\r\nNAME=private-file-value\r\nFOO='literal $DOLLAR'\n",
    )
    .unwrap();
    for files in [
        "./settings.env",
        "[settings.env, {path: optional.env, required: false}]",
        "[{path: settings.env, format: raw}]",
    ] {
        fs::write(
            subdir.join("compose.yaml"),
            format!("services: {{app: {{image: demo, env_file: {files}}}}}"),
        )
        .unwrap();
        let output = store
            .bolt()
            .args(["compose", "-f", "nested/compose.yaml", "config"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let normalized = String::from_utf8(output.stdout).unwrap();
        assert!(!normalized.contains("private-file-value"));
        assert!(normalized.contains("settings.env"));
        fs::write(subdir.join("compose.yaml"), normalized).unwrap();
        let output = store
            .bolt()
            .args([
                "compose",
                "-f",
                "nested/compose.yaml",
                "config",
                "--services",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"app\n");
    }
}

#[test]
fn invalid_env_files_fail_the_whole_project_without_disclosing_contents() {
    let store = Store::new();
    fs::create_dir(store.0.join("folder")).unwrap();
    fs::write(store.0.join("folder/good"), "NAME=ok").unwrap();
    std::os::unix::fs::symlink("folder/good", store.0.join("link")).unwrap();
    std::os::unix::fs::symlink("folder", store.0.join("linkdir")).unwrap();
    fs::write(store.0.join("too-large"), "X".repeat(131073)).unwrap();
    for source in [
        "missing",
        "[{path: missing}]",
        "folder",
        "too-large",
        "/dev/null",
        "'${UNSET}missing'",
        "[{path: folder, required: false}]",
        "[{path: folder/good, unsupported: 1}]",
        "[{path: folder/good, format: sh}]",
        "[[folder/good, true, raw]]",
        "false",
        "['']",
    ] {
        let yaml = format!("services: {{app: {{image: demo, env_file: {source}}}}}");
        store.compose(&yaml, &["config"], 125);
    }
    for source in [
        "link",
        "linkdir/good",
        "folder/../folder/good",
        "[{path: link, required: false}]",
        "[{path: missing, required: 'false'}]",
    ] {
        store.accept(&format!(
            "services: {{app: {{image: demo, env_file: {source}}}}}"
        ));
    }
    fs::write(store.0.join("broken"), "A=ok\nTOKEN=secret-sentinel${BAD\n").unwrap();
    let output = store.compose(
        "services: {app: {image: demo, env_file: [{path: broken, required: false}]}}",
        &["up"],
        125,
    );
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("line 2") && !message.contains("secret-sentinel"),
        "{message}"
    );
    assert!(output.stdout.is_empty());
}

// The expected values were recorded from Docker Compose 5.8.1.
#[test]
fn short_notations_and_variables_match_docker_compose() {
    let store = Store::new();
    fs::write(
        store.0.join(".env"),
        "TAG=1.2\nPORT=8080\nEMPTY=\nHERE=from-file\n",
    )
    .unwrap();
    fs::write(
        store.0.join("app.env"),
        "TAG_COPY=$TAG\nHIDDEN=1\nTOKEN=private-file-value\n",
    )
    .unwrap();
    let yaml = r#"
version: "3.8"
name: Demo_App
x-common: &common
  environment: &env {COUNT: 1, DEBUG: true, RATIO: 3.10, NOTHING: null}
  restart: unless-stopped
services:
  web:
    <<: *common
    image: "nginx:${TAG}"
    command: nginx -g "daemon off;" ${EMPTY:-fallback} $$HOME
    entrypoint: /entry.sh
    env_file: app.env
    environment:
      <<: *env
      HERE:
      HIDDEN:
    ports: ["${PORT}:80", 81, "127.0.0.1::90", "3000-3001:4000-4001", "53:53/udp"]
    volumes: ["./src/../site:/site:ro", "data:/data/", /anonymous]
    healthcheck: {test: curl -f localhost, interval: 90s, retries: "3"}
    mem_limit: 1.5g
    cpus: "0.5"
    labels: [a=b, c]
    depends_on: [db]
    build: {context: ./web, args: [TAG, UNKNOWN, X=1]}
  db: {image: postgres, stop_grace_period: 1m, links: [cache]}
  cache: {image: redis}
  debug: {image: demo, profiles: [tools]}
volumes: {data: , unused: {}}
"#;
    fs::write(store.0.join("compose.yaml"), yaml).unwrap();
    let out = store
        .bolt()
        .env("HERE", "from-shell")
        .args(["compose", "config", "--format", "json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let warnings = String::from_utf8(out.stderr).unwrap();
    assert!(warnings.contains("version field is obsolete"), "{warnings}");
    let project: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let root = store.0.canonicalize().unwrap();
    let path = |name: &str| root.join(name).to_str().unwrap().to_owned();
    assert_eq!(project["name"], "demo_app");
    assert_eq!(
        project["volumes"],
        serde_json::json!({"data": {"name": "demo_app_data"}})
    );
    assert!(project["services"].get("debug").is_none());
    assert_eq!(project["services"]["db"]["stop_grace_period"], "1m0s");
    assert!(project["services"]["db"]["depends_on"]["cache"].is_object());
    let web = &project["services"]["web"];
    for (field, expected) in [
        ("image", serde_json::json!("nginx:1.2")),
        (
            "command",
            serde_json::json!(["nginx", "-g", "daemon off;", "fallback", "$$HOME"]),
        ),
        ("entrypoint", serde_json::json!(["/entry.sh"])),
        (
            "environment",
            serde_json::json!({"COUNT": "1", "DEBUG": "true", "RATIO": "3.1", "NOTHING": null, "HERE": "from-shell", "HIDDEN": null}),
        ),
        (
            "ports",
            serde_json::json!([
                {"mode": "ingress", "target": 80, "published": "8080", "protocol": "tcp"},
                {"mode": "ingress", "target": 81, "protocol": "tcp"},
                {"mode": "ingress", "host_ip": "127.0.0.1", "target": 90, "protocol": "tcp"},
                {"mode": "ingress", "target": 4000, "published": "3000", "protocol": "tcp"},
                {"mode": "ingress", "target": 4001, "published": "3001", "protocol": "tcp"},
                {"mode": "ingress", "target": 53, "published": "53", "protocol": "udp"},
            ]),
        ),
        (
            "volumes",
            serde_json::json!([
                {"type": "bind", "source": path("site"), "target": "/site", "read_only": true, "bind": {}},
                {"type": "volume", "source": "data", "target": "/data", "volume": {}},
                {"type": "volume", "target": "/anonymous"},
            ]),
        ),
        (
            "healthcheck",
            serde_json::json!({"test": ["CMD-SHELL", "curl -f localhost"], "interval": "1m30s", "retries": 3}),
        ),
        ("mem_limit", serde_json::json!("1610612736")),
        ("cpus", serde_json::json!(0.5)),
        ("labels", serde_json::json!({"a": "b", "c": ""})),
        (
            "build",
            serde_json::json!({"context": path("web"), "dockerfile": "Dockerfile", "args": {"TAG": "1.2", "X": "1"}}),
        ),
        ("restart", serde_json::json!("unless-stopped")),
    ] {
        assert_eq!(web[field], expected, "{field}");
    }
    assert!(!String::from_utf8(out.stdout)
        .unwrap()
        .contains("private-file-value"));
    // Printed output is a valid project with the same meaning.
    let first = store.compose(yaml, &["config"], 0).stdout;
    let second = store.compose(std::str::from_utf8(&first).unwrap(), &["config"], 0);
    assert_eq!(
        String::from_utf8(first).unwrap(),
        String::from_utf8(second.stdout).unwrap()
    );
    let shown = store.compose(yaml, &["--profile", "tools", "config", "--services"], 0);
    assert_eq!(shown.stdout, b"cache\ndb\ndebug\nweb\n");
    let literal = store.compose(yaml, &["config", "--no-interpolate"], 125);
    assert!(String::from_utf8_lossy(&literal.stderr).contains("host port"));
}

#[test]
fn project_name_and_environment_sources_have_a_fixed_order() {
    let store = Store::new();
    let yaml = "name: $NAMED\nservices: {a: {image: '${COMPOSE_PROJECT_NAME}-${WHO-none}'}}";
    fs::write(store.0.join(".env"), "NAMED=declared\nWHO=default\n").unwrap();
    fs::write(store.0.join("one.env"), "NAMED=one\nWHO=first\n").unwrap();
    fs::write(store.0.join("two.env"), "WHO=${NAMED}-two\n").unwrap();
    for (args, shell, expected) in [
        (&[][..], None, "declared-default"),
        (&["-p", "flag"], None, "flag-default"),
        (&["--env-file", "one.env"], None, "one-first"),
        (
            &["--env-file", "one.env", "--env-file=two.env"],
            None,
            "one-one-two",
        ),
        (&[], Some("shell"), "declared-shell"),
    ] {
        fs::write(store.0.join("compose.yaml"), yaml).unwrap();
        let mut command = store.bolt();
        if let Some(who) = shell {
            command.env("WHO", who);
        }
        let out = command
            .arg("compose")
            .args(args)
            .args(["config", "--images"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), expected);
    }
    for args in [
        &["-p", "Bad Name", "config"][..],
        &["-p", "a", "-p", "b", "config"],
        &["--env-file", "absent.env", "config"],
        &["--unknown", "config"],
    ] {
        store.compose(yaml, args, 125);
    }
    // Commands find the file from a directory below the project.
    let nested = store.0.join("src/deep");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join(".env"), "WHO=nearest\n").unwrap();
    let out = store
        .bolt()
        .current_dir(nested)
        .args(["compose", "config", "--images"])
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"declared-nearest\n");
}

#[test]
#[ignore = "requires a native Alpine rootfs and rootless namespaces"]
fn text_commands_created_binds_and_older_volumes_run() {
    use sha2::{Digest, Sha256};
    let store = setup();
    let yaml = r#"
name: upgrade
services:
  a:
    image: demo
    command: sh -ec 'cat /data/old; echo "$$WORD" > /out/new'
    environment: [WORD]
    volumes: ["data:/data", "./made/here:/out"]
volumes: {data: }
"#;
    // The name that older versions gave this volume.
    let file = store.0.canonicalize().unwrap().join("compose.yaml");
    let hash = format!("{:x}", Sha256::digest(file.to_str().unwrap().as_bytes()));
    let old = format!("compose-{}_data", &hash[..20]);
    let volume = |args: &[&str]| {
        let out = store.bolt().arg("volume").args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    volume(&["create", &old]);
    fs::write(
        store.0.join("store/volumes").join(&old).join("old"),
        "kept\n",
    )
    .unwrap();
    fs::write(store.0.join("compose.yaml"), yaml).unwrap();
    let out = store
        .bolt()
        .env("WORD", "hello")
        .args(["compose", "up"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"kept\n");
    assert_eq!(
        fs::read_to_string(store.0.join("made/here/new")).unwrap(),
        "hello\n"
    );
    assert!(!volume(&["ls"]).contains("upgrade_data"));
}

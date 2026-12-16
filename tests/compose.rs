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
        "{external: 'true'}",
        "{external: {name: cache}}",
        "{external: true, driver: local}",
        "{external: true, labels: {project: test}}",
        "{external: true, name: '../outside'}",
        "{external: true, name: ''}",
        "{external: true, name: /outside}",
        "[shared-files, true]",
    ] {
        let bad = yaml.replace("{external: true, name: shared-files}", invalid);
        store.compose(&bad, &["config", "--quiet"], 125);
    }
    let mixed = yaml.replace("{external: false}", "{name: shared-files}");
    store.compose(&mixed, &["config"], 125);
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
fn reject_invalid_or_unsupported_jobs_before_launch() {
    let store = Store::new();
    for option in [
        "volumes: [/data]",
        "ports: ['0.0.0.0:1000:1000']",
        "ports: ['127.0.0.1:9000:80/udp']",
        "ports: ['9000:80'], network_mode: none",
        "volumes: ['missing:/data']",
        "network_mode: service:missing",
        "volumes: ['./a/../b:/data']",
        "build: https://example.com/context",
        "network_mode: host",
        "privileged: maybe",
        "cap_add: [NET]",
        "cap_drop: [CAP_UNKNOWN]",
        "security_opt: [seccomp=unconfined]",
        "working_dir: relative",
        "cpus: 0",
        "mem_limit: 10",
        "pids_limit: 0",
        "environment: [SECRET]",
        "environment: [A=1, A=2]",
        "environment: {A: '${SECRET}'}",
        "depends_on: [missing]",
        "depends_on: [job]",
        "depends_on: {job: {condition: service_healthy}}",
        "read_only: true, read_only: false",
    ] {
        let yaml = format!("services:\n  job: {{image: demo, command: [echo], {option}}}");
        store.compose(&yaml, &["config"], 125);
    }
    for spec in [
        "services: {}",
        "services: {job: {image: demo, command: echo}}",
        "services: {job: {image: demo, command: ['']}}",
        "services: {job: {image: demo, command: [echo, 7]}}",
        "services: {job: {image: demo, command: [echo, '$HOME']}}",
        r#"services: {job: {image: demo, command: [echo, "a\0b"]}}"#,
        "services: {job: {image: demo, entrypoint: echo}}",
        "services: {job: {image: demo, entrypoint: ['']}}",
        "services: {job: {image: demo, entrypoint: [echo, false]}}",
        "services: {job: {image: demo, entrypoint: [echo, '$PATH']}}",
        r#"services: {job: {image: demo, entrypoint: [echo, "a\0b"]}}"#,
        "services: {job: {image: demo, entrypoint: []}}",
        "services: {job: {image: demo, entrypoint: [], command: []}}",
        "services: {job: {image: '-e', command: [echo]}}",
        "services: {job: {image: demo, command: [echo]}, job: {image: demo, command: [echo]}}",
        "services: {a: {image: demo, command: [echo], depends_on: [b]}, b: {image: demo, command: [echo], depends_on: [a]}}",
    ] {
        store.compose(spec, &["config"], 125);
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
#[ignore = "requires crane, a native Alpine rootfs and rootless namespaces"]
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
    store.compose(
        &yaml.replace("network_mode: service:web", "ports: ['31002:8090']"),
        &["config"],
        125,
    );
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
        store.compose(&invalid, &["config"], 125);
    }
    assert!(!store.0.join("store").exists());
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
        yaml.replace("api, Site.test", "api, API"),
        yaml.replace("api, Site.test", "WEB"),
        yaml.replace("api, Site.test", "db"),
        yaml.replace("default: null", "default: {aliases: [SITE.test]}"),
        yaml.replace("default: null", "missing: {}"),
        yaml.replace("default: null", "default: {}, other: {}"),
        yaml.replace("default: null", "default: {ipv4_address: 10.0.2.99}"),
        yaml.replace("default: null", "default: {aliases: api}"),
        yaml.replace("default: null", "default: []"),
        yaml.replace("default: null", "default: [[oops]]"),
        yaml.replace("default: null", "default: {aliases: [7]}"),
        yaml.replace("default: null", "default: {aliases: [bad_name]}"),
        yaml.replace("default: null", "default: {aliases: [127.0.0.1]}"),
        yaml.replace("default: null", "default: {aliases: ['']}"),
        yaml.replace("Site.test", "x.LocalHost"),
        yaml.replace("Site.test", "localhost"),
        yaml.replace("Site.test", "bad..name"),
        yaml.replace("Site.test", &"a".repeat(64)),
        yaml.replace("Site.test", &format!("{longest}z")),
        yaml.replace("    networks:", "    network_mode: none\n    networks:"),
    ] {
        store.compose(&invalid, &["config"], 125);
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
    for invalid in [
        default.replacen("    image:", "    network_mode: loopback\n    image:", 1),
        project.replace("internal: true", "external: true"),
        project.replace("internal: true", "internal: 'true'"),
        project.replace("internal: true", ""),
        project.replace("driver: bridge", "driver: host"),
        project.replace("backend:", "other:"),
        project.replace("backend:", "other: {internal: true}\n  backend:"),
        project.replace("[backend]", "[backend, backend]"),
        project.replace("[backend]", "[]"),
        project.replace("[backend]", "[backend]\n    network_mode: none"),
        project.replacen("networks: [backend]", "network_mode: bridge", 1),
    ] {
        store.compose(&invalid, &["config"], 125);
    }
    assert!(!store.0.join("store").exists());
}

#[test]
fn env_file_paths_are_project_relative_and_config_keeps_values_private() {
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
        "link",
        "linkdir/good",
        "folder",
        "too-large",
        "folder/../folder/good",
        "/etc/passwd",
        "'$HOME/.env'",
        "[{path: link, required: false}]",
        "[{path: folder, required: false}]",
        "[{path: missing, required: 'false'}]",
        "[{path: folder/good, unsupported: 1}]",
        "[{path: folder/good, format: sh}]",
        "[[folder/good, true, raw]]",
        "{path: folder/good}",
        "false",
        "['']",
    ] {
        let yaml = format!("services: {{app: {{image: demo, env_file: {source}}}}}");
        store.compose(&yaml, &["config"], 125);
    }
    fs::write(store.0.join("broken"), "A=ok\nTOKEN=secret-sentinel$BAD\n").unwrap();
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
